#!/usr/bin/env python3
"""Mocked tests for the independent Android visual interaction diagnostic."""
import sqlite3
import struct
import tempfile
from contextlib import ExitStack
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import verify_android_visual as visual


TITLES = [
    "Cadillac Desert - Marc Reisner (1986)",
    "The WEIRDest People in the World - Joseph Henrich (2020)",
    "The Man Who Mistook His Wife for a Hat",
    "Sample card three",
    "Sample card four",
    "Sample card five",
]
FIRST_ID = "entry-1"
OPEN_ID = "event-open"
SKIP_ID = "event-skip"


def make_screen(path, width=540, height=960):
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + struct.pack(">I", 13) + b"IHDR"
                    + struct.pack(">II", width, height))


def make_database(path, events=None):
    if events is None:
        events = [
            (1, OPEN_ID, FIRST_ID, "action", "open", None),
            (2, SKIP_ID, FIRST_ID, "action", "skip", None),
            (3, "event-undo", FIRST_ID, "undo", None, SKIP_ID),
        ]
    connection = sqlite3.connect(path)
    try:
        connection.executescript(
            "CREATE TABLE editions (edition_id TEXT, series TEXT, edition_number INTEGER);"
            "CREATE TABLE entries (entry_id TEXT, edition_id TEXT, ordinal INTEGER, title TEXT);"
            "CREATE TABLE local_sync_outbox (sequence INTEGER, local_event_id TEXT, "
            "wire_event_id TEXT, acknowledged INTEGER);"
            "CREATE TABLE events (sequence INTEGER, event_id TEXT, entry_id TEXT, "
            "kind TEXT, action TEXT, target_event_id TEXT);"
        )
        connection.execute("INSERT INTO editions VALUES ('sample', 'Sample', 15)")
        connection.executemany(
            "INSERT INTO entries VALUES (?, 'sample', ?, ?)",
            [(f"entry-{index}", index, title)
             for index, title in enumerate(TITLES, start=1)],
        )
        connection.executemany("INSERT INTO events VALUES (?, ?, ?, ?, ?, ?)", events)
        connection.execute(
            "INSERT INTO local_sync_outbox SELECT sequence, event_id, 'wire-' || sequence, 0 FROM events")
        connection.commit()
    finally:
        connection.close()


class CompactLayoutTests(unittest.TestCase):
    def test_compact_buttons_are_translated_to_screenshot_coordinates(self):
        self.assertEqual(visual.compact_button_center(540, 960, "OPEN"), (270, 628))
        self.assertEqual(visual.compact_button_center(540, 960, "BACK"), (270, 652))
        self.assertEqual(visual.compact_button_center(540, 960, "UNDO"), (456, 140))

    def test_rejects_noncompact_dimensions_and_unknown_controls(self):
        with self.assertRaisesRegex(ValueError, "compact"):
            visual.compact_button_center(1200, 800, "OPEN")
        with self.assertRaisesRegex(ValueError, "unknown compact control"):
            visual.compact_button_center(540, 960, "SAVE")

    def test_screenshot_dimensions_are_read_from_png_header(self):
        with tempfile.TemporaryDirectory() as directory:
            screenshot = Path(directory) / "screen.png"
            make_screen(screenshot, 360, 800)
            self.assertEqual(visual.screenshot_dimensions(screenshot), (360, 800))


class InteractionTests(unittest.TestCase):
    def test_ocr_and_real_adb_input_drive_open_back_swipe_and_undo(self):
        states = iter([
            "SKULLFEED CARD 10F 6 6 IN DECK Cadillac Desert OPEN SUMMARY UNDO",
            "SUMMARY Cadillac Desert BACK SHOW MORE",
            "SKULLFEED CARD 1 OF 6 6 IN DECK Cadillac Desert OPEN SUMMARY UNDO",
            "SKULLFEED CARD 2 OF 6 5 IN DECK The WEIRDest People in the World UNDO",
            "SKULLFEED CARD 1 OF 6 6 IN DECK Cadillac Desert OPEN SUMMARY UNDO",
        ])
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)

            def capture(adb, destination, name, **kwargs):
                frame = destination / f"{name}.png"
                make_screen(frame)
                return frame

            def recognize(screenshot, destination, name, **kwargs):
                text = next(states)
                (destination / f"{name}.ocr.txt").write_text(text + "\n")
                return text

            with patch.object(visual.verify_emulator, "screencap", side_effect=capture), \
                    patch.object(visual.verify_emulator, "recognize_screenshot",
                                 side_effect=recognize), \
                    patch.object(visual.verify_emulator, "tap") as tap, \
                    patch.object(visual.verify_emulator, "swipe") as swipe:
                visual.drive_visual_interactions("/fake/adb", output, port=5560)

            self.assertEqual([call.args[1:3] for call in tap.call_args_list], [
                (270, 628), (270, 652), (456, 140)])
            self.assertEqual(swipe.call_args.args[1:5], (421, 499, 118, 499))
            self.assertEqual(swipe.call_args.kwargs["duration_ms"], 300)
            self.assertEqual(swipe.call_args.kwargs["port"], 5560)
            self.assertEqual(sorted(path.name for path in output.glob("*.png")), [
                "visual_deck_after_back.png", "visual_deck_after_swipe.png",
                "visual_deck_after_undo.png", "visual_deck_start.png",
                "visual_reader_open.png",
            ])
            self.assertEqual(sorted(path.name for path in output.glob("*.ocr.txt")), [
                "visual_deck_after_back.ocr.txt", "visual_deck_after_swipe.ocr.txt",
                "visual_deck_after_undo.ocr.txt", "visual_deck_start.ocr.txt",
                "visual_reader_open.ocr.txt",
            ])

    def test_home_screen_wait_asserts_the_app_content_is_not_visible(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            screenshot = output / "home.png"
            make_screen(screenshot)
            with patch.object(visual.verify_emulator, "screencap", return_value=screenshot):
                with patch.object(visual.verify_emulator, "recognize_screenshot",
                                  return_value="Settings Calendar Skullfeed"):
                    frame, text = visual.wait_for_ocr_state(
                        "/fake/adb", output, "home", [], "Android Home",
                        excluded=["Cadillac Desert", "CARD 1 OF 6", "OPEN SUMMARY"],
                        timeout=0)
            self.assertEqual(frame, screenshot)
            self.assertEqual(text, "Settings Calendar Skullfeed")

    def test_home_screen_wait_rejects_a_still_visible_deck(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            screenshot = output / "home.png"
            make_screen(screenshot)
            with patch.object(visual.verify_emulator, "screencap", return_value=screenshot):
                with patch.object(visual.verify_emulator, "recognize_screenshot",
                                  return_value="SKULLFEED CARD 1 OF 6 Cadillac Desert OPEN SUMMARY"):
                    with self.assertRaisesRegex(ValueError, "Android Home"):
                        visual.wait_for_ocr_state(
                            "/fake/adb", output, "home", [], "Android Home",
                            excluded=["Cadillac Desert", "CARD 1 OF 6", "OPEN SUMMARY"],
                            timeout=0)

    def test_state_wait_reports_missing_ocr_text(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            screenshot = output / "bad.png"
            make_screen(screenshot)
            with patch.object(visual.verify_emulator, "screencap", return_value=screenshot), \
                    patch.object(visual.verify_emulator, "recognize_screenshot",
                                 return_value="Android splash"):
                with self.assertRaisesRegex(ValueError, "timed out waiting for visual state"):
                    visual.wait_for_ocr_state(
                        "/fake/adb", output, "bad", ["Cadillac Desert"], "startup",
                        timeout=0, clock=lambda: 1.0)


class RotationTests(unittest.TestCase):
    def test_user_rotation_is_pinned_to_the_selected_emulator(self):
        result = SimpleNamespace(returncode=0)
        with patch.object(visual.verify_emulator.subprocess, "run", return_value=result) as run:
            visual.set_display_rotation("/fake/adb", 1, port=5560)
        self.assertEqual(run.call_args.args[0], [
            "/fake/adb", "-s", "emulator-5560", "shell", "cmd", "window",
            "user-rotation", "lock", "1",
        ])
        self.assertTrue(run.call_args.kwargs["check"])

    def test_portrait_landscape_portrait_checks_content_dimensions_and_database(self):
        expected_content = (
            "SKULLFEED CARD 1 OF 6 6 IN DECK Cadillac Desert OPEN SUMMARY UNDO")
        dimensions = {
            "visual_rotation_portrait_before": (540, 960),
            "visual_rotation_landscape": (960, 540),
            "visual_rotation_portrait_after": (540, 960),
        }
        captured = []
        recognized = []

        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            baseline = output / "reader.sqlite3"
            make_database(baseline)

            def capture(adb, destination, name, **kwargs):
                captured.append(name)
                frame = destination / f"{name}.png"
                make_screen(frame, *dimensions[name])
                return frame

            def recognize(screenshot, destination, name, **kwargs):
                recognized.append(name)
                return expected_content

            def snapshot(adb, destination, package, *, name, **kwargs):
                database = destination / name
                make_database(database)
                return database

            with patch.object(visual, "set_display_rotation") as rotate, \
                    patch.object(visual.verify_emulator, "screencap", side_effect=capture), \
                    patch.object(visual.verify_emulator, "recognize_screenshot",
                                 side_effect=recognize), \
                    patch.object(visual, "capture_database", side_effect=snapshot):
                visual.drive_app_rotation(
                    "/fake/adb", output, visual.PACKAGE_NAME, baseline, port=5560)

        self.assertEqual(captured, list(dimensions))
        self.assertEqual(recognized, list(dimensions))
        self.assertEqual([call.args[1] for call in rotate.call_args_list], [0, 1, 0])
        self.assertTrue(all(call.args[0] == "/fake/adb" for call in rotate.call_args_list))
        self.assertTrue(all(call.kwargs["port"] == 5560 for call in rotate.call_args_list))

    def test_blank_landscape_frame_fails_rotation_acceptance(self):
        expected_content = "SKULLFEED CARD 1 OF 6 6 IN DECK Cadillac Desert OPEN SUMMARY UNDO"
        now = [0.0]

        def clock():
            now[0] += 100
            return now[0]

        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            baseline = output / "reader.sqlite3"
            make_database(baseline)

            def capture(adb, destination, name, **kwargs):
                frame = destination / f"{name}.png"
                make_screen(frame, 540, 960)
                return frame

            with patch.object(visual, "set_display_rotation") as rotate, \
                    patch.object(visual.verify_emulator, "screencap", side_effect=capture), \
                    patch.object(visual.verify_emulator, "recognize_screenshot",
                                 side_effect=[expected_content, ""]):
                with self.assertRaisesRegex(ValueError, "Deck in landscape"):
                    visual.drive_app_rotation(
                        "/fake/adb", output, visual.PACKAGE_NAME, baseline,
                        port=5560, clock=clock, sleep=lambda _seconds: None)

        self.assertEqual([call.args[1] for call in rotate.call_args_list], [0, 1])

    def test_rotation_rejects_frames_that_do_not_reverse_dimensions(self):
        expected_content = "SKULLFEED CARD 1 OF 6 6 IN DECK Cadillac Desert OPEN SUMMARY UNDO"

        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            baseline = output / "reader.sqlite3"
            make_database(baseline)

            def capture(adb, destination, name, **kwargs):
                frame = destination / f"{name}.png"
                make_screen(frame, 540, 960)
                return frame

            with patch.object(visual, "set_display_rotation"), \
                    patch.object(visual.verify_emulator, "screencap", side_effect=capture), \
                    patch.object(visual.verify_emulator, "recognize_screenshot",
                                 return_value=expected_content):
                with self.assertRaisesRegex(ValueError, "landscape dimensions"):
                    visual.drive_app_rotation(
                        "/fake/adb", output, visual.PACKAGE_NAME, baseline,
                        port=5560, timeout=0)

    def test_rotation_rejects_any_extra_persisted_event(self):
        expected_content = "SKULLFEED CARD 1 OF 6 6 IN DECK Cadillac Desert OPEN SUMMARY UNDO"

        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            baseline = output / "reader.sqlite3"
            make_database(baseline)

            def capture(adb, destination, name, **kwargs):
                frame = destination / f"{name}.png"
                make_screen(frame, *(960, 540) if "landscape" in name else (540, 960))
                return frame

            def snapshot(adb, destination, package, *, name, **kwargs):
                database = destination / name
                make_database(database, [
                    (1, OPEN_ID, FIRST_ID, "action", "open", None),
                    (2, SKIP_ID, FIRST_ID, "action", "skip", None),
                    (3, "event-undo", FIRST_ID, "undo", None, SKIP_ID),
                    (4, "unexpected", FIRST_ID, "action", "save", None),
                ])
                return database

            with patch.object(visual, "set_display_rotation"), \
                    patch.object(visual.verify_emulator, "screencap", side_effect=capture), \
                    patch.object(visual.verify_emulator, "recognize_screenshot",
                                 return_value=expected_content), \
                    patch.object(visual, "capture_database", side_effect=snapshot):
                with self.assertRaisesRegex(ValueError, "unexpected persisted events"):
                    visual.drive_app_rotation(
                        "/fake/adb", output, visual.PACKAGE_NAME, baseline,
                        port=5560, timeout=0)


class DatabaseTests(unittest.TestCase):
    def test_run_as_snapshot_is_pinned_to_the_selected_emulator_and_saved(self):
        payload = b"SQLite database bytes"
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            with patch.object(visual.verify_emulator.subprocess, "run",
                              return_value=SimpleNamespace(returncode=0, stdout=payload,
                                                           stderr=b"")) as run:
                database = visual.capture_database(
                    "/fake/adb", output, visual.PACKAGE_NAME, port=5560)
            self.assertEqual(database.read_bytes(), payload)
        self.assertEqual(run.call_args.args[0], [
            "/fake/adb", "-s", "emulator-5560", "exec-out", "run-as",
            visual.PACKAGE_NAME, "cat", "files/reader.sqlite3",
        ])

    def test_exact_open_skip_undo_history_and_restored_deck_state_pass(self):
        with tempfile.TemporaryDirectory() as directory:
            database = Path(directory) / "reader.sqlite3"
            make_database(database)
            visual.assert_database_state(database)

    def test_wrong_undo_target_fails_exact_state_assertion(self):
        with tempfile.TemporaryDirectory() as directory:
            database = Path(directory) / "reader.sqlite3"
            make_database(database, [
                (1, OPEN_ID, FIRST_ID, "action", "open", None),
                (2, SKIP_ID, FIRST_ID, "action", "skip", None),
                (3, "event-undo", FIRST_ID, "undo", None, OPEN_ID),
            ])
            with self.assertRaisesRegex(ValueError, "Undo did not target the Skip"):
                visual.assert_database_state(database)

    def test_extra_event_fails_exact_history_assertion(self):
        with tempfile.TemporaryDirectory() as directory:
            database = Path(directory) / "reader.sqlite3"
            make_database(database, [
                (1, OPEN_ID, FIRST_ID, "action", "open", None),
                (2, SKIP_ID, FIRST_ID, "action", "skip", None),
                (3, "event-undo", FIRST_ID, "undo", None, SKIP_ID),
                (4, "unexpected", FIRST_ID, "action", "save", None),
            ])
            with self.assertRaisesRegex(ValueError, "unexpected persisted events"):
                visual.assert_database_state(database)

    def test_duplicate_wire_ids_fail_even_when_local_events_are_correct(self):
        with tempfile.TemporaryDirectory() as temp:
            database = Path(temp) / "reader.sqlite3"
            make_database(database)
            connection = sqlite3.connect(database)
            try:
                connection.execute("UPDATE local_sync_outbox SET wire_event_id = 'duplicate'")
                connection.commit()
            finally:
                connection.close()
            with self.assertRaisesRegex(ValueError, "outbox"):
                visual.assert_database_state(database)

    def test_lifecycle_database_comparison_uses_durable_logical_state(self):
        with tempfile.TemporaryDirectory() as directory:
            before = Path(directory) / "before.sqlite3"
            after = Path(directory) / "after.sqlite3"
            make_database(before)
            make_database(after)
            visual.assert_database_unchanged(before, after)

            changed = Path(directory) / "changed.sqlite3"
            make_database(changed, [
                (1, OPEN_ID, FIRST_ID, "action", "open", None),
                (2, SKIP_ID, FIRST_ID, "action", "skip", None),
                (3, "event-undo", FIRST_ID, "undo", None, OPEN_ID),
            ])
            with self.assertRaisesRegex(ValueError, "SQLite state changed"):
                visual.assert_database_unchanged(before, changed)


class LifecycleTests(unittest.TestCase):
    def test_home_force_stop_and_pid_queries_are_serial_pinned(self):
        outputs = [
            SimpleNamespace(returncode=0, stdout="1234\n", stderr=""),
            SimpleNamespace(returncode=0, stdout="", stderr=""),
            SimpleNamespace(returncode=0, stdout="", stderr=""),
            SimpleNamespace(returncode=1, stdout="", stderr=""),
        ]
        with patch.object(visual.verify_emulator.subprocess, "run", side_effect=outputs) as run:
            self.assertEqual(visual.get_app_pid(
                "/fake/adb", visual.PACKAGE_NAME, port=5560), 1234)
            visual.send_home("/fake/adb", port=5560)
            visual.force_stop_app("/fake/adb", visual.PACKAGE_NAME, port=5560)
            self.assertIsNone(visual.get_app_pid(
                "/fake/adb", visual.PACKAGE_NAME, port=5560))
        self.assertEqual([call.args[0] for call in run.call_args_list], [
            ["/fake/adb", "-s", "emulator-5560", "shell", "pidof", visual.PACKAGE_NAME],
            ["/fake/adb", "-s", "emulator-5560", "shell", "input", "keyevent", "3"],
            ["/fake/adb", "-s", "emulator-5560", "shell", "am", "force-stop",
             visual.PACKAGE_NAME],
            ["/fake/adb", "-s", "emulator-5560", "shell", "pidof", visual.PACKAGE_NAME],
        ])

    def test_home_resume_force_stop_and_relaunch_preserve_pid_and_sqlite_state(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            baseline = output / "reader.sqlite3"
            pids = iter([1234, 1234, None, 5678])
            order = []
            screenshots = []

            def capture(adb, destination, package, *, name, **kwargs):
                order.append(("snapshot", name))
                return destination / name

            def screenshot(adb, destination, name, expected, state, **kwargs):
                order.append(("screenshot", name))
                screenshots.append((name, tuple(expected), tuple(kwargs.get("excluded", []))))
                return destination / f"{name}.png", "screen"

            with ExitStack() as stack:
                stack.enter_context(patch.object(visual, "get_app_pid",
                                                 side_effect=lambda *args, **kwargs: next(pids)))
                stack.enter_context(patch.object(visual, "send_home",
                                                 side_effect=lambda *args, **kwargs:
                                                 order.append(("home",))))
                stack.enter_context(patch.object(visual, "force_stop_app",
                                                 side_effect=lambda *args, **kwargs:
                                                 order.append(("force-stop",))))
                stack.enter_context(patch.object(visual.verify_emulator, "launch_app",
                                                 side_effect=lambda *args, **kwargs:
                                                 order.append(("launch",))))
                stack.enter_context(patch.object(visual, "wait_for_ocr_state",
                                                 side_effect=screenshot))
                stack.enter_context(patch.object(visual, "capture_database", side_effect=capture))
                stack.enter_context(patch.object(
                    visual, "assert_database_state",
                    side_effect=lambda database: order.append(("validate", database.name))))
                stack.enter_context(patch.object(
                    visual, "assert_database_unchanged",
                    side_effect=lambda original, current: order.append(("compare", current.name))))
                visual.drive_app_lifecycle(
                    "/fake/adb", output, visual.PACKAGE_NAME, visual.COMPONENT,
                    baseline, port=5560, run_deadline=100)

        self.assertEqual(order, [
            ("home",), ("screenshot", "visual_after_home"),
            ("snapshot", "reader_after_home.sqlite3"),
            ("validate", "reader_after_home.sqlite3"),
            ("compare", "reader_after_home.sqlite3"),
            ("launch",), ("screenshot", "visual_after_resume"),
            ("snapshot", "reader_after_resume.sqlite3"),
            ("validate", "reader_after_resume.sqlite3"),
            ("compare", "reader_after_resume.sqlite3"),
            ("force-stop",), ("screenshot", "visual_after_force_stop"),
            ("snapshot", "reader_after_force_stop.sqlite3"),
            ("validate", "reader_after_force_stop.sqlite3"),
            ("compare", "reader_after_force_stop.sqlite3"),
            ("launch",), ("screenshot", "visual_after_relaunch"),
            ("snapshot", "reader_after_relaunch.sqlite3"),
            ("validate", "reader_after_relaunch.sqlite3"),
            ("compare", "reader_after_relaunch.sqlite3"),
        ])
        self.assertEqual(screenshots, [
            ("visual_after_home", (), tuple(visual.HOME_SCREEN_EXCLUDED)),
            ("visual_after_resume", tuple(visual.DECK_OCR_EXPECTED), ()),
            ("visual_after_force_stop", (), tuple(visual.HOME_SCREEN_EXCLUDED)),
            ("visual_after_relaunch", tuple(visual.DECK_OCR_EXPECTED), ()),
        ])

    def test_resume_rejects_a_changed_process_id(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            baseline = output / "reader.sqlite3"
            with ExitStack() as stack:
                stack.enter_context(patch.object(visual, "get_app_pid",
                                                 side_effect=[1234, 4321]))
                stack.enter_context(patch.object(visual, "send_home"))
                stack.enter_context(patch.object(visual, "wait_for_ocr_state",
                                                 return_value=(output / "screen.png", "screen")))
                stack.enter_context(patch.object(visual, "capture_database",
                                                 return_value=baseline))
                stack.enter_context(patch.object(visual, "assert_database_state"))
                stack.enter_context(patch.object(visual, "assert_database_unchanged"))
                launch = stack.enter_context(patch.object(visual.verify_emulator, "launch_app"))
                with self.assertRaisesRegex(ValueError, "changed.*PID: 1234 -> 4321"):
                    visual.drive_app_lifecycle(
                        "/fake/adb", output, visual.PACKAGE_NAME, visual.COMPONENT, baseline)
            launch.assert_called_once()


class RunTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.apk = self.root / "app-debug.apk"
        self.apk.write_bytes(b"debug apk")
        self.output = self.root / "visual-evidence"
        self.args = SimpleNamespace(apk=self.apk, output=self.output,
                                    component=visual.COMPONENT)

    def test_run_uses_isolated_emulator_helpers_and_skips_accessibility_gate(self):
        process = SimpleNamespace(pid=123, poll=lambda: None)
        order = []

        def record(name):
            return lambda *args, **kwargs: order.append(name)

        with patch.object(visual.verify_emulator, "EMULATOR_PORT", 5560), \
                patch.object(visual.verify_emulator, "find_adb", return_value="/fake/adb"), \
                patch.object(visual.verify_emulator, "boot_emulator",
                             side_effect=lambda *args, **kwargs:
                             order.append("boot") or process) as boot, \
                patch.object(visual.verify_emulator, "wait_for_boot", side_effect=record("boot-wait")), \
                patch.object(visual.verify_emulator, "set_screen_size", side_effect=record("size")), \
                patch.object(visual.verify_emulator, "install_apk", side_effect=record("install")), \
                patch.object(visual.verify_emulator, "clear_app_data", side_effect=record("clear")), \
                patch.object(visual.verify_emulator, "launch_app", side_effect=record("launch")), \
                patch.object(visual.verify_emulator, "drive_gestures",
                             side_effect=AssertionError("accessibility gate must not run")), \
                patch.object(visual, "drive_visual_interactions", side_effect=record("visual")), \
                patch.object(visual, "capture_database",
                             side_effect=lambda *args, **kwargs:
                             order.append("snapshot") or self.root / "reader.sqlite3"), \
                patch.object(visual, "assert_database_state", side_effect=record("sqlite")), \
                patch.object(visual, "drive_app_rotation", side_effect=record("rotation")), \
                patch.object(visual.verify_emulator, "dump_logcat"), \
                patch.object(visual.verify_emulator, "kill_emulator",
                             side_effect=record("kill")) as kill:
            with patch.object(visual, "drive_app_lifecycle",
                              side_effect=record("lifecycle")):
                visual.run(self.args)

        self.assertEqual(order, [
            "boot", "boot-wait", "size", "install", "clear", "launch",
            "visual", "snapshot", "sqlite", "rotation", "lifecycle", "kill",
        ])
        self.assertEqual(boot.call_args.args, ("/fake/adb",))
        self.assertEqual(boot.call_args.kwargs["port"], 5560)
        kill.assert_called_once_with(process)

    def test_nonempty_output_is_preserved_before_any_emulator_boot(self):
        self.output.mkdir()
        sentinel = self.output / "previous.png"
        sentinel.write_bytes(b"previous visual evidence")
        with patch.object(visual.verify_emulator, "find_adb", return_value="/fake/adb"), \
                patch.object(visual.verify_emulator, "boot_emulator") as boot:
            with self.assertRaisesRegex(ValueError, "--output must be empty"):
                visual.run(self.args)
        boot.assert_not_called()
        self.assertEqual(sentinel.read_bytes(), b"previous visual evidence")


if __name__ == "__main__":
    unittest.main()
