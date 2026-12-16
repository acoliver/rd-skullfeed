#!/usr/bin/env python3
"""Mocked tests for the independent Android visual interaction diagnostic."""
import sqlite3
import struct
import tempfile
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
                patch.object(visual.verify_emulator, "dump_logcat"), \
                patch.object(visual.verify_emulator, "kill_emulator",
                             side_effect=record("kill")) as kill:
            visual.run(self.args)

        self.assertEqual(order, [
            "boot", "boot-wait", "size", "install", "clear", "launch",
            "visual", "snapshot", "sqlite", "kill",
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
