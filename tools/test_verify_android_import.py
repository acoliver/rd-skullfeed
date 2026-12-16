"""Tests for Android import verification sequencing and diagnostics."""
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import verify_android_import as importer
import verify_android_visual as visual


class ImmediateShareTests(unittest.TestCase):
    def test_native_deck_is_visible_before_text_share_and_no_media_store_fixture_is_created(self):
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp)
            order = []

            def launch(*args, **kwargs):
                order.append("launch")

            def wait(*args, **kwargs):
                order.append("visible-deck")

            def share(*args, **kwargs):
                order.append("share:" + args[2])

            def state(*args, **kwargs):
                order.append("state:" + args[3])

            with patch.object(importer.em, "launch_app", side_effect=launch) as launch_app, \
                    patch.object(importer.visual, "wait_for_ocr_state", side_effect=wait) as wait_for_deck, \
                    patch.object(importer, "share", side_effect=share), \
                    patch.object(importer, "verify_import_state", side_effect=state), \
                    patch.object(importer, "provider_document") as create_media_store_fixture:
                importer.verify_immediate("/fake/adb", output, 123.0)

            self.assertEqual(order, [
                "launch", "visible-deck", "share:first", "state:first",
                "share:duplicate", "state:duplicate", "share:invalid", "state:invalid",
            ])
            launch_app.assert_called_once_with(
                "/fake/adb", visual.COMPONENT, run_deadline=123.0)
            self.assertEqual(wait_for_deck.call_args.args[2], "immediate_initial_deck")
            self.assertEqual(wait_for_deck.call_args.args[3], visual.DECK_OCR_EXPECTED)
            create_media_store_fixture.assert_not_called()

    def test_immediate_share_expected_revisions_keep_duplicate_out_and_quarantine_invalid(self):
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp)
            states = []

            with patch.object(importer.em, "launch_app"), \
                    patch.object(importer.visual, "wait_for_ocr_state"), \
                    patch.object(importer, "share"), \
                    patch.object(importer, "verify_import_state",
                                 side_effect=lambda adb, out, deadline, name, expected:
                                 states.append((name, expected))):
                importer.verify_immediate("/fake/adb", output, 123.0)

            sample = (Path(importer.__file__).resolve().parents[1] /
                      "dev-docs/sample-edition.md").read_bytes()
            edition = sample.replace(b"Cadillac Desert", b"Field Notes")
            expected_revisions = [(sample,), (edition,)]
            self.assertEqual(states, [
                ("first", expected_revisions),
                ("duplicate", expected_revisions),
                ("invalid", expected_revisions),
            ])


class ImportStateTests(unittest.TestCase):
    def test_duplicate_and_invalid_imports_leave_revisions_stable_with_expected_inbox_state(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            database = root / "reader.sqlite3"
            sample = (Path(importer.__file__).resolve().parents[1] /
                      "dev-docs/sample-edition.md").read_bytes()
            edition = sample.replace(b"Cadillac Desert", b"Field Notes")
            expected = [(sample,), (edition,)]
            connection = sqlite3.connect(database)
            try:
                connection.execute("CREATE TABLE edition_revisions (raw BLOB, import_order INTEGER)")
                connection.executemany("INSERT INTO edition_revisions VALUES (?, ?)",
                                       [(sample, 1), (edition, 2)])
                connection.execute("CREATE TABLE entries (id INTEGER)")
                connection.executemany("INSERT INTO entries VALUES (?)", [(index,) for index in range(6)])
                connection.commit()
            finally:
                connection.close()

            with patch.object(importer.subprocess, "check_output",
                              side_effect=["", "files/inbox/quarantine/invalid.txt"]), \
                    patch.object(importer.visual, "capture_database", return_value=database):
                importer.verify_import_state("/fake/adb", root, time.monotonic() + 100,
                                             "duplicate", expected)
                importer.verify_import_state("/fake/adb", root, time.monotonic() + 100,
                                             "invalid", expected)


class ColdPathTests(unittest.TestCase):
    def test_default_verification_still_prepares_media_store_before_view_share(self):
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp)
            order = []

            def prepare(*args):
                order.append("media-store")
                return "content://media/external/downloads/42"

            def share(*args):
                order.append("share:" + args[2])
                self.assertEqual(args[5], "content://media/external/downloads/42")

            with patch.object(importer, "provider_document", side_effect=prepare), \
                    patch.object(importer, "share", side_effect=share), \
                    patch.object(importer, "verify_import_state",
                                 side_effect=lambda *args: order.append("state:" + args[3])):
                importer.verify("/fake/adb", output, time.monotonic() + 100)

            self.assertEqual(order, [
                "media-store", "share:open", "state:open", "share:first", "state:first",
                "share:duplicate", "state:duplicate", "share:invalid", "state:invalid",
            ])

class MainTests(unittest.TestCase):
    def _patch_setup(self, process):
        return [
            patch.object(importer.em, "find_adb", return_value="/fake/adb"),
            patch.object(importer.em, "validate_apk", side_effect=lambda path: path),
            patch.object(importer.em, "boot_emulator", return_value=process),
            patch.object(importer.em, "wait_for_boot"),
            patch.object(importer.em, "_ensure_emulator_alive"),
            patch.object(importer.em, "set_screen_size"),
            patch.object(importer.em, "install_apk"),
            patch.object(importer.em, "kill_emulator"),
        ]

    def test_flag_is_forwarded_and_failure_diagnostics_are_preserved(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            apk = root / "app.apk"
            output = root / "output"
            process = SimpleNamespace()
            patches = self._patch_setup(process)
            with patch.object(sys, "argv", ["verify_android_import.py", "--apk", str(apk),
                                             "--output", str(output), "--immediate-share"]), \
                    patch.object(importer, "verify", side_effect=ValueError("am start timeout")) as verify, \
                    patch.object(importer.em, "dump_logcat",
                                 side_effect=RuntimeError("logcat unavailable")), \
                    patches[0], patches[1], patches[2], patches[3], patches[4], patches[5], \
                    patches[6], patches[7]:
                with self.assertRaisesRegex(ValueError, "am start timeout"):
                    importer.main()

            self.assertTrue(verify.call_args.kwargs["immediate_share"])
            self.assertIn("am start timeout", (output / "failure.txt").read_text())
            self.assertIn("logcat unavailable", (output / "logcat_error.txt").read_text())



class AmStartDiagnosticsTests(unittest.TestCase):
    def test_status_timeout_fails_even_when_adb_returns_zero_and_preserves_output(self):
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp)
            with patch.object(importer.subprocess, "run",
                              return_value=SimpleNamespace(returncode=0,
                                                           stdout="Status: timeout\n",
                                                           stderr="")):
                with self.assertRaisesRegex(ValueError, "am start.*timeout"):
                    importer.share("/fake/adb", output, "first", "text", time.monotonic() + 100, None)

            diagnostic = output / "first_am_start.log"
            self.assertTrue(diagnostic.is_file())
            self.assertIn("Status: timeout", diagnostic.read_text())

    def test_process_timeout_fails_explicitly_and_preserves_partial_output(self):
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp)
            timeout = subprocess.TimeoutExpired(
                ["adb", "shell", "am", "start"], 3, output=b"partial am output",
                stderr=b"partial am error")
            with patch.object(importer.subprocess, "run", side_effect=timeout):
                with self.assertRaisesRegex(ValueError, "am start.*timeout"):
                    importer.share("/fake/adb", output, "first", "text", time.monotonic() + 100, None)

            diagnostic = (output / "first_am_start.log").read_text()
            self.assertIn("partial am output", diagnostic)
            self.assertIn("partial am error", diagnostic)


if __name__ == "__main__":
    unittest.main()
