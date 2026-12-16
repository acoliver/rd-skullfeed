#!/usr/bin/env python3
"""Independent screenshot/OCR Android interaction diagnostic.

This visual smoke test supplements, and does not replace, the mandatory
accessibility gate in verify_emulator.py. It uses real screenshots and touch
input on a dedicated read-only AVD, then reads the app's SQLite database with
run-as to verify the resulting Open/Back/Skip/Undo state. It also locks that
AVD through portrait/landscape/portrait and checks visible content and events.
"""
from __future__ import annotations

import argparse
from contextlib import closing
from pathlib import Path
import re
import sqlite3
import struct
import subprocess
import sys
import time

import verify_emulator

PACKAGE_NAME = verify_emulator.PACKAGE_NAME
COMPONENT = f"{PACKAGE_NAME}/android.app.NativeActivity"
SCREEN_SIZE = verify_emulator.SCREEN_SIZE
COMPACT_WIDTH = 800
RUN_TIMEOUT = verify_emulator.RUN_TIMEOUT
VISUAL_STATE_TIMEOUT = verify_emulator.UI_TIMEOUT
VISUAL_POLL_INTERVAL = verify_emulator.UI_POLL_INTERVAL
ADB_TIMEOUT = verify_emulator.ADB_TIMEOUT
PORTRAIT_ROTATION = 0
LANDSCAPE_ROTATION = 1
BUTTON_ANCHORS = {
    # Compact layout placements after its Android system-bar inset adjustment.
    "OPEN": (0.05, 0.95, 0.30),
    "BACK": (0.05, 0.95, 0.27),
    "UNDO": (0.73, 0.96, 0.90),
}
SAMPLE_ENTRY_COUNT = 6
FIRST_TITLE = "Cadillac Desert"
SECOND_TITLE = "WEIRDest People in the World"
DECK_OCR_EXPECTED = [
    "SKULLFEED", "CARD 1 OF 6", "6 IN DECK", FIRST_TITLE, "OPEN SUMMARY", "UNDO",
]
HOME_SCREEN_EXCLUDED = [FIRST_TITLE, "CARD 1 OF 6", "OPEN SUMMARY"]


def screenshot_dimensions(screenshot: Path) -> tuple[int, int]:
    """Read the PNG dimensions from a captured Android frame."""
    with screenshot.open("rb") as stream:
        header = stream.read(24)
    if len(header) < 24 or header[:8] != b"\x89PNG\r\n\x1a\n" or header[12:16] != b"IHDR":
        raise ValueError(f"invalid PNG screenshot: {screenshot}")
    width, height = struct.unpack(">II", header[16:24])
    if width < 1 or height < 1:
        raise ValueError(f"invalid screenshot dimensions {width}x{height}: {screenshot}")
    return width, height


def compact_button_center(width: int, height: int, control: str) -> tuple[int, int]:
    """Translate compact-layout button anchors into Android screenshot pixels."""
    if width < 1 or height < 1:
        raise ValueError(f"invalid Android screenshot dimensions {width}x{height}")
    if width >= COMPACT_WIDTH and width >= height:
        raise ValueError(
            f"Android screenshot is {width}x{height}, not the compact portrait layout")
    try:
        left, right, placement_y = BUTTON_ANCHORS[control]
    except KeyError as error:
        raise ValueError(f"unknown compact control {control!r}") from error
    adjusted_y = 0.092 + placement_y * 0.846
    return int((left + right) * 0.5 * width), int((1.0 - adjusted_y) * height)


def wait_for_ocr_state(adb, output: Path, name: str, expected: list[str], state: str,
                       timeout: float = VISUAL_STATE_TIMEOUT, *,
                       port: int = verify_emulator.EMULATOR_PORT,
                       run_deadline: float | None = None,
                       excluded: list[str] | None = None,
                       dimensions: tuple[int, int] | None = None,
                       clock=time.monotonic, sleep=time.sleep) -> tuple[Path, str]:
    """Capture and OCR real screens until the requested visible state appears."""
    deadline = clock() + timeout
    if run_deadline is not None:
        deadline = min(deadline, run_deadline)
    last_error = None
    first_attempt = True
    while first_attempt or clock() < deadline:
        first_attempt = False
        screenshot = verify_emulator.screencap(
            adb, output, name, port=port, run_deadline=deadline)
        text = verify_emulator.recognize_screenshot(
            screenshot, output, name, run_deadline=deadline,
            psm="6" if dimensions and dimensions[0] > dimensions[1] else "3")
        try:
            # Tesseract often joins the card number and OF as e.g. 10F.
            text = re.sub(r"(CARD +[1-6]) *0F\b", r"\1 OF", text, flags=re.I)
            verify_emulator.assert_ocr_contains(text, expected, state)
            if dimensions and screenshot_dimensions(screenshot) != dimensions:
                raise ValueError(f"{state} dimensions not yet {dimensions}")
            if excluded:
                normalized = verify_emulator.normalized_text(text)
                visible = [item for item in excluded
                           if verify_emulator.normalized_text(item) in normalized]
                if visible:
                    raise ValueError(
                        f"{state} unexpectedly contains visible OCR text {visible!r}; "
                        f"OCR was: {text!r}")
            return screenshot, text
        except ValueError as error:
            last_error = error
        remaining = deadline - clock()
        if remaining <= 0:
            break
        sleep(min(VISUAL_POLL_INTERVAL, remaining))
    raise ValueError(
        f"timed out waiting for visual state {state!r}; "
        f"last screenshot: {output / (name + '.png')}; {last_error}") from last_error


def drive_visual_interactions(adb, output: Path,
                              port: int = verify_emulator.EMULATOR_PORT,
                              run_deadline: float | None = None, *,
                              clock=time.monotonic, sleep=time.sleep) -> None:
    """Use OCR-gated screenshots and touch input for compact Deck Open/Back/Undo."""
    start, _ = wait_for_ocr_state(
        adb, output, "visual_deck_start", DECK_OCR_EXPECTED, "initial compact Deck",
        timeout=verify_emulator.STARTUP_TIMEOUT, port=port, run_deadline=run_deadline,
        clock=clock, sleep=sleep)
    width, height = screenshot_dimensions(start)
    open_x, open_y = compact_button_center(width, height, "OPEN")
    verify_emulator.tap(adb, open_x, open_y, port=port, run_deadline=run_deadline)

    reader, _ = wait_for_ocr_state(
        adb, output, "visual_reader_open", ["SUMMARY", FIRST_TITLE, "BACK"],
        "reader opened from compact Deck", port=port, run_deadline=run_deadline,
        clock=clock, sleep=sleep)
    reader_width, reader_height = screenshot_dimensions(reader)
    back_x, back_y = compact_button_center(reader_width, reader_height, "BACK")
    verify_emulator.tap(adb, back_x, back_y, port=port, run_deadline=run_deadline)

    deck_after_back, _ = wait_for_ocr_state(
        adb, output, "visual_deck_after_back", DECK_OCR_EXPECTED, "Deck after Back",
        port=port, run_deadline=run_deadline, clock=clock, sleep=sleep)
    deck_width, deck_height = screenshot_dimensions(deck_after_back)
    verify_emulator.swipe(
        adb, int(deck_width * 0.78), int(deck_height * 0.52),
        int(deck_width * 0.22), int(deck_height * 0.52),
        duration_ms=300, port=port, run_deadline=run_deadline)

    skipped, _ = wait_for_ocr_state(
        adb, output, "visual_deck_after_swipe",
        ["CARD 2 OF 6", "5 IN DECK", SECOND_TITLE, "UNDO"],
        "Deck after left swipe", port=port, run_deadline=run_deadline,
        clock=clock, sleep=sleep)
    skipped_width, skipped_height = screenshot_dimensions(skipped)
    undo_x, undo_y = compact_button_center(skipped_width, skipped_height, "UNDO")
    verify_emulator.tap(adb, undo_x, undo_y, port=port, run_deadline=run_deadline)

    wait_for_ocr_state(
        adb, output, "visual_deck_after_undo", DECK_OCR_EXPECTED, "Deck after Undo",
        port=port, run_deadline=run_deadline, clock=clock, sleep=sleep)


def drive_app_rotation(adb, output: Path, package: str, baseline: Path,
                       port: int = verify_emulator.EMULATOR_PORT,
                       run_deadline: float | None = None, *,
                       timeout: float = VISUAL_STATE_TIMEOUT,
                       clock=time.monotonic, sleep=time.sleep) -> None:
    """Accept portrait-to-landscape-to-portrait while preserving app state."""
    set_display_rotation(adb, PORTRAIT_ROTATION, port=port, run_deadline=run_deadline)
    portrait_before, _ = wait_for_ocr_state(
        adb, output, "visual_rotation_portrait_before", DECK_OCR_EXPECTED,
        "Deck in portrait before rotation", timeout=timeout, port=port,
        run_deadline=run_deadline, clock=clock, sleep=sleep)
    portrait_dimensions = screenshot_dimensions(portrait_before)
    if portrait_dimensions[0] >= portrait_dimensions[1]:
        raise ValueError(
            f"expected portrait dimensions before rotation, got {portrait_dimensions}")

    set_display_rotation(adb, LANDSCAPE_ROTATION, port=port, run_deadline=run_deadline)
    landscape, _ = wait_for_ocr_state(
        adb, output, "visual_rotation_landscape", DECK_OCR_EXPECTED,
        "Deck in landscape", dimensions=portrait_dimensions[::-1], timeout=timeout, port=port,
        run_deadline=run_deadline, clock=clock, sleep=sleep)
    landscape_dimensions = screenshot_dimensions(landscape)
    expected_landscape = (portrait_dimensions[1], portrait_dimensions[0])
    if landscape_dimensions != expected_landscape:
        raise ValueError(
            f"expected landscape dimensions {expected_landscape} after rotation, "
            f"got {landscape_dimensions}")

    set_display_rotation(adb, PORTRAIT_ROTATION, port=port, run_deadline=run_deadline)
    portrait_after, _ = wait_for_ocr_state(
        adb, output, "visual_rotation_portrait_after", DECK_OCR_EXPECTED,
        "Deck after returning to portrait", dimensions=portrait_dimensions, timeout=timeout, port=port,
        run_deadline=run_deadline, clock=clock, sleep=sleep)
    returned_dimensions = screenshot_dimensions(portrait_after)
    if returned_dimensions != portrait_dimensions:
        raise ValueError(
            f"expected portrait dimensions to return to {portrait_dimensions}, "
            f"got {returned_dimensions}")

    database = capture_database(
        adb, output, package, port=port, run_deadline=run_deadline,
        name="reader_after_rotation.sqlite3")
    assert_database_state(database)
    assert_database_unchanged(baseline, database)


def capture_database(adb, output: Path, package: str = PACKAGE_NAME,
                     port: int = verify_emulator.EMULATOR_PORT,
                     run_deadline: float | None = None, *,
                     name: str = "reader.sqlite3") -> Path:
    """Read the app-private SQLite file through run-as without modifying it."""
    database = output / name
    result = verify_emulator.subprocess.run(
        verify_emulator.adb_command(
            adb, "exec-out", "run-as", package, "cat", "files/reader.sqlite3", port=port),
        capture_output=True,
        timeout=verify_emulator.bounded_timeout(ADB_TIMEOUT, run_deadline),
        check=False)
    if result.returncode != 0:
        stderr = result.stderr.decode(errors="replace") if isinstance(result.stderr, bytes) else result.stderr
        raise ValueError(
            f"could not read {package} SQLite database using run-as: {stderr.strip()}")
    if not result.stdout:
        raise ValueError(f"run-as returned an empty SQLite database for {package}")
    database.write_bytes(result.stdout)
    return database


def send_home(adb, port: int = verify_emulator.EMULATOR_PORT,
              run_deadline: float | None = None) -> None:
    """Send Android Home to the selected disposable emulator."""
    verify_emulator.subprocess.run(
        verify_emulator.adb_command(adb, "shell", "input", "keyevent", "3", port=port),
        capture_output=True,
        timeout=verify_emulator.bounded_timeout(ADB_TIMEOUT, run_deadline),
        check=True)


def set_display_rotation(adb, rotation: int,
                         port: int = verify_emulator.EMULATOR_PORT,
                         run_deadline: float | None = None) -> None:
    """Lock rotation on the explicitly selected harness-owned emulator."""
    if rotation not in (PORTRAIT_ROTATION, LANDSCAPE_ROTATION):
        raise ValueError(f"unsupported Android user rotation {rotation!r}")
    verify_emulator.subprocess.run(
        verify_emulator.adb_command(
            adb, "shell", "cmd", "window", "user-rotation", "lock", str(rotation),
            port=port),
        capture_output=True,
        timeout=verify_emulator.bounded_timeout(ADB_TIMEOUT, run_deadline),
        check=True)


def force_stop_app(adb, package: str = PACKAGE_NAME,
                   port: int = verify_emulator.EMULATOR_PORT,
                   run_deadline: float | None = None) -> None:
    """Force-stop only the diagnostic package on the selected emulator."""
    verify_emulator.subprocess.run(
        verify_emulator.adb_command(adb, "shell", "am", "force-stop", package, port=port),
        capture_output=True,
        timeout=verify_emulator.bounded_timeout(ADB_TIMEOUT, run_deadline),
        check=True)


def get_app_pid(adb, package: str = PACKAGE_NAME,
                port: int = verify_emulator.EMULATOR_PORT,
                run_deadline: float | None = None) -> int | None:
    """Return the selected package's process ID, or None if it is not running."""
    result = verify_emulator.subprocess.run(
        verify_emulator.adb_command(adb, "shell", "pidof", package, port=port),
        capture_output=True, text=True,
        timeout=verify_emulator.bounded_timeout(ADB_TIMEOUT, run_deadline),
        check=False)
    output = result.stdout.strip()
    if result.returncode == 1 and not output and not result.stderr.strip():
        return None
    if result.returncode != 0:
        raise ValueError(f"could not query {package} process ID: {result.stderr.strip()}")
    pids = output.split()
    if not pids or any(not pid.isdecimal() for pid in pids):
        raise ValueError(f"invalid process ID response for {package}: {output!r}")
    return int(pids[0])


def assert_database_state(database: Path) -> None:
    """Require the exact Open, Skip, Undo event history and restored six-card deck."""
    if not database.is_file():
        raise ValueError(f"Android SQLite evidence missing: {database}")
    uri = database.resolve().as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True, timeout=5)) as connection:
        integrity = connection.execute("PRAGMA integrity_check").fetchone()[0]
        if integrity != "ok":
            raise ValueError(f"Android SQLite integrity check failed: {integrity}")
        entries = connection.execute(
            "SELECT e.entry_id, e.title FROM entries e "
            "JOIN editions d USING (edition_id) "
            "ORDER BY d.series COLLATE NOCASE, d.edition_number, e.ordinal, e.entry_id"
        ).fetchall()
        events = connection.execute(
            "SELECT sequence, event_id, entry_id, kind, action, target_event_id "
            "FROM events ORDER BY sequence"
        ).fetchall()

        pending = connection.execute(
            "SELECT sequence, local_event_id, wire_event_id, acknowledged "
            "FROM local_sync_outbox ORDER BY sequence"
        ).fetchall()

    if len(entries) != SAMPLE_ENTRY_COUNT:
        raise ValueError(
            f"expected the six-card sample edition in Android SQLite, found {len(entries)} entries")
    first_id, first_title = entries[0]
    if FIRST_TITLE.casefold() not in first_title.casefold():
        raise ValueError(f"first sample card is not {FIRST_TITLE!r}: {first_title!r}")
    if SECOND_TITLE.casefold() not in entries[1][1].casefold():
        raise ValueError(f"second sample card is not {SECOND_TITLE!r}: {entries[1][1]!r}")

    expected = [
        (1, first_id, "action", "open"),
        (2, first_id, "action", "skip"),
        (3, first_id, "undo", None),
    ]
    actual = [
        (sequence, entry_id, kind, action)
        for sequence, _event_id, entry_id, kind, action, _target_event_id in events
    ]
    if actual != expected:
        raise ValueError(f"unexpected persisted events after visual interaction: {actual!r}")
    if not events[0][1] or not events[1][1] or events[0][1] == events[1][1]:
        raise ValueError("Open and Skip events do not have distinct persisted event IDs")
    if events[2][5] != events[1][1]:
        raise ValueError("Undo did not target the Skip event")

    if ([(seq, local, ack) for seq, local, _, ack in pending]
            != [(event[0], event[1], 0) for event in events]
            or len({wire for _, _, wire, _ in pending if wire}) != len(events)):
        raise ValueError("expected a distinct pending outbox ID for every local event")

    undone = {target for _, _, _, kind, _, target in events if kind == "undo"}
    state = {
        entry_id: {"title": title, "saved": False, "read": False, "queued": True}
        for entry_id, title in entries
    }
    for _, event_id, entry_id, kind, action, _ in events:
        if kind == "undo" or event_id in undone:
            continue
        if entry_id not in state:
            raise ValueError(f"event {event_id} refers to missing entry {entry_id}")
        entry_state = state[entry_id]
        if action == "save":
            entry_state["saved"] = True
            entry_state["queued"] = False
        elif action in ("skip", "more"):
            entry_state["queued"] = False
        elif action == "read":
            entry_state["read"] = True
        elif action == "unread":
            entry_state["read"] = False
        elif action == "unsave":
            entry_state["saved"] = False
        elif action != "open":
            raise ValueError(f"unknown persisted reader action {action!r}")
    unexpected_state = {
        entry_id: entry_state for entry_id, entry_state in state.items()
        if entry_state["saved"] or entry_state["read"] or not entry_state["queued"]
    }
    if unexpected_state:
        raise ValueError(
            f"Undo did not restore the exact initial deck state: {unexpected_state!r}")


def _database_logical_state(database: Path) -> tuple[str, ...]:
    if not database.is_file():
        raise ValueError(f"Android SQLite evidence missing: {database}")
    uri = database.resolve().as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True, timeout=5)) as connection:
        integrity = connection.execute("PRAGMA integrity_check").fetchone()[0]
        if integrity != "ok":
            raise ValueError(f"Android SQLite integrity check failed: {integrity}")
        return tuple(connection.iterdump())


def assert_database_unchanged(before: Path, after: Path) -> None:
    """Require the durable SQLite schema and contents to survive a lifecycle step."""
    if _database_logical_state(before) != _database_logical_state(after):
        raise ValueError(f"Android SQLite state changed across lifecycle: {after}")


def _assert_lifecycle_database(adb, output: Path, package: str, baseline: Path,
                               phase: str, port: int,
                               run_deadline: float | None) -> None:
    database = capture_database(
        adb, output, package, port=port, run_deadline=run_deadline,
        name=f"reader_after_{phase}.sqlite3")
    assert_database_state(database)
    assert_database_unchanged(baseline, database)


def drive_app_lifecycle(adb, output: Path, package: str, component: str,
                        baseline: Path,
                        port: int = verify_emulator.EMULATOR_PORT,
                        run_deadline: float | None = None) -> None:
    """Verify Home/resume and force-stop/relaunch screens and durable app state."""
    initial_pid = get_app_pid(adb, package, port=port, run_deadline=run_deadline)
    if initial_pid is None:
        raise ValueError(f"{package} is not running before Android Home")

    send_home(adb, port=port, run_deadline=run_deadline)
    wait_for_ocr_state(
        adb, output, "visual_after_home", [], "Android Home after Home",
        port=port, run_deadline=run_deadline, excluded=HOME_SCREEN_EXCLUDED)
    _assert_lifecycle_database(adb, output, package, baseline, "home", port, run_deadline)

    verify_emulator.launch_app(adb, component, port=port, run_deadline=run_deadline)
    resumed_pid = get_app_pid(adb, package, port=port, run_deadline=run_deadline)
    if resumed_pid != initial_pid:
        raise ValueError(
            f"resuming from Android Home changed {package} PID: "
            f"{initial_pid} -> {resumed_pid}")
    wait_for_ocr_state(
        adb, output, "visual_after_resume", DECK_OCR_EXPECTED,
        "Deck after resuming from Android Home", port=port, run_deadline=run_deadline)
    _assert_lifecycle_database(adb, output, package, baseline, "resume", port, run_deadline)

    force_stop_app(adb, package, port=port, run_deadline=run_deadline)
    if get_app_pid(adb, package, port=port, run_deadline=run_deadline) is not None:
        raise ValueError(f"{package} process remained alive after force-stop")
    wait_for_ocr_state(
        adb, output, "visual_after_force_stop", [], "Android Home after force-stop",
        port=port, run_deadline=run_deadline, excluded=HOME_SCREEN_EXCLUDED)
    _assert_lifecycle_database(
        adb, output, package, baseline, "force_stop", port, run_deadline)

    verify_emulator.launch_app(adb, component, port=port, run_deadline=run_deadline)
    wait_for_ocr_state(
        adb, output, "visual_after_relaunch", DECK_OCR_EXPECTED,
        "Deck after process relaunch", port=port, run_deadline=run_deadline)
    relaunched_pid = get_app_pid(adb, package, port=port, run_deadline=run_deadline)
    if relaunched_pid is None:
        raise ValueError(f"{package} process did not start after force-stop")
    _assert_lifecycle_database(
        adb, output, package, baseline, "relaunch", port, run_deadline)


def run(args) -> None:
    adb = verify_emulator.find_adb()
    apk = verify_emulator.validate_apk(args.apk)
    component = verify_emulator.validate_component(args.component)
    package = component.split("/", maxsplit=1)[0]
    if package != PACKAGE_NAME:
        raise ValueError(f"visual diagnostic only supports the debug package {PACKAGE_NAME}")

    output = args.output.resolve()
    if output.exists() and any(output.iterdir()):
        raise ValueError("--output must be empty; previous Android visual evidence is preserved")
    output.mkdir(parents=True, exist_ok=True)
    run_deadline = time.monotonic() + RUN_TIMEOUT
    port = verify_emulator.EMULATOR_PORT
    emulator_process = verify_emulator.boot_emulator(adb, port=port)
    try:
        verify_emulator.wait_for_boot(
            adb, timeout=verify_emulator.BOOT_TIMEOUT, process=emulator_process,
            port=port, run_deadline=run_deadline)
        verify_emulator._ensure_emulator_alive(emulator_process)
        verify_emulator.set_screen_size(adb, SCREEN_SIZE, port=port,
                                        run_deadline=run_deadline)
        verify_emulator.install_apk(adb, apk, port=port, run_deadline=run_deadline)
        verify_emulator._ensure_emulator_alive(emulator_process)
        verify_emulator.clear_app_data(adb, package, port=port, run_deadline=run_deadline)
        verify_emulator.launch_app(adb, component, port=port, run_deadline=run_deadline)
        verify_emulator._ensure_emulator_alive(emulator_process)
        drive_visual_interactions(adb, output, port=port, run_deadline=run_deadline)
        database = capture_database(adb, output, package, port=port,
                                    run_deadline=run_deadline)
        assert_database_state(database)
        drive_app_rotation(
            adb, output, package, database, port=port, run_deadline=run_deadline)
        drive_app_lifecycle(
            adb, output, package, component, database, port=port,
            run_deadline=run_deadline)
    except Exception:
        try:
            verify_emulator.dump_logcat(adb, output, port=port, run_deadline=run_deadline)
        except Exception as log_error:
            print(f"Could not preserve emulator logcat: {log_error}", file=sys.stderr)
        raise
    finally:
        verify_emulator.kill_emulator(emulator_process)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--apk", type=Path, required=True,
                        help="path to the built Skullfeed debug APK")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--component", default=COMPONENT,
                        help="explicit Skullfeed package/activity component")
    args = parser.parse_args()
    try:
        run(args)
    except (ValueError, OSError, sqlite3.Error, subprocess.SubprocessError) as error:
        print(f"Android visual diagnostic FAILED: {error}", file=sys.stderr)
        return 1
    print(f"Android visual diagnostic passed: {args.output.resolve()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
