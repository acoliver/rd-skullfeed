#!/usr/bin/env python3
"""Run the native Skullfeed reader through real Xvfb input and UI assertions.

Python 3.10+, standard library only. The gate requires Xvfb, xdotool, xwd,
Tesseract, and the lavapipe Vulkan ICD; missing prerequisites fail closed.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time

from xwd_image import XwdFrame, decode_xwd, frame_difference, write_png

ROOT = Path(__file__).resolve().parents[1]
SCREEN = "1600x1200x24"
LAVAPIPE_ICD = Path("/usr/share/vulkan/icd.d/lvp_icd.json")
DISPLAY_START_TIMEOUT = 10
APPEARANCE_TIMEOUT = 180
FRAME_SETTLE_SECONDS = 0.4
STATE_TIMEOUT = 60
MIN_FRAME_DIFFERENCE = 0.001
SKIPPED_CARD_TITLE = "the man who mistook his wife for a hat"
POINTER_BUTTON_ANCHORS = {"SKIP": (0.54, 0.71, 0.21), "UNDO": (0.035, 0.22, 0.13), "OPEN": (0.33, 0.51, 0.21)}


def prerequisites():
    tools = {}
    for tool in ("Xvfb", "xdotool", "xwd", "tesseract"):
        executable = shutil.which(tool)
        if not executable:
            raise ValueError(
                f"required window prerequisite missing: {tool}; install xvfb, "
                "xdotool, x11-apps and tesseract; native acceptance NOT verified")
        tools[tool] = executable
    if not LAVAPIPE_ICD.is_file():
        raise ValueError(
            f"lavapipe Vulkan ICD missing: {LAVAPIPE_ICD}; "
            "native acceptance NOT verified")
    binary = ROOT / "target" / "debug" / "skullfeed"
    if not binary.is_file():
        raise ValueError(
            "skullfeed reader binary missing; first run cargo xtask build; "
            "native acceptance NOT verified")
    return tools, binary.resolve()


def log_tail(path: Path, count: int = 30) -> str:
    from collections import deque

    if not path.is_file():
        return "(log not created)\n"
    with path.open(errors="replace") as stream:
        return "".join(deque(stream, maxlen=count)) or "(log is empty)\n"


def start_xvfb(xvfb_path: str, log_path: Path, environment: dict[str, str]):
    """Start Xvfb on an unused local display without connecting to ambient X servers."""
    errors = []
    with log_path.open("w") as log:
        for number in range(100, 600):
            socket_path = Path("/tmp/.X11-unix") / f"X{number}"
            lock_path = Path(f"/tmp/.X{number}-lock")
            if socket_path.exists() or lock_path.exists():
                continue
            process = subprocess.Popen(
                [xvfb_path, f":{number}", "-screen", "0", SCREEN, "-noreset", "-nolisten", "tcp"],
                cwd=ROOT, env=environment, stdin=subprocess.DEVNULL,
                stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
            deadline = time.monotonic() + DISPLAY_START_TIMEOUT
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    errors.append(f":{number} exited with {process.returncode}")
                    break
                if socket_path.exists():
                    return process, f":{number}"
                time.sleep(0.05)
            else:
                errors.append(f":{number} did not create its X11 socket")
            stop_process(process)
    raise ValueError(
        f"could not start isolated Xvfb on an unused display: {', '.join(errors[-5:])}\n"
        f"xvfb.log (last 20 lines):\n{log_tail(log_path, 20)}")



def stop_process(process):
    """Terminate a process group and escalate if it does not stop promptly."""
    if process.poll() is not None:
        return
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait(timeout=5)


def display_environment(display: str, data_dir: Path | None = None):
    environment = dict(os.environ, DISPLAY=display,
                       VK_DRIVER_FILES=str(LAVAPIPE_ICD))
    environment.pop("WAYLAND_DISPLAY", None)
    environment.pop("SKULLFEED_IMPORT", None)
    if data_dir is not None:
        environment["SKULLFEED_DATA_DIR"] = str(data_dir)
    return environment


def click(xdo: str, display: str, window_id: str, x: int, y: int):
    """Inject a real pointer click at window-relative coordinates."""
    environment = display_environment(display)
    subprocess.run(
        [xdo, "mousemove", "--sync", "--window", window_id, str(x), str(y)],
        env=environment, check=True, timeout=10)
    subprocess.run([xdo, "click", "--clearmodifiers", "1"],
                   env=environment, check=True, timeout=10)
    time.sleep(FRAME_SETTLE_SECONDS)


def pointer_button_center(width: int, height: int, key_name: str) -> tuple[int, int]:
    """Return physical top-left-origin coordinates for a desktop button anchor."""
    if width < 1 or height < 1:
        raise ValueError(f"invalid native window size {width}x{height}")
    try:
        left, right, bottom = POINTER_BUTTON_ANCHORS[key_name]
    except KeyError as error:
        raise ValueError(f"no pointer smoke target for button {key_name!r}") from error
    return int((left + right) * 0.5 * width), int((1.0 - bottom) * height)


def key(xdo: str, display: str, window_id: str, *keysyms: str):
    """Focus the native window, then send real X11 keyboard events to it."""
    environment = display_environment(display)
    subprocess.run([xdo, "windowfocus", "--sync", window_id],
                   env=environment, check=True, timeout=10)
    subprocess.run([xdo, "key", "--clearmodifiers", "--window", window_id, *keysyms],
                   env=environment, check=True, timeout=10)
    time.sleep(FRAME_SETTLE_SECONDS)


def window_center(xdo: str, display: str, window_id: str):
    result = subprocess.run(
        [xdo, "getwindowgeometry", "--shell", window_id],
        env=display_environment(display), capture_output=True, text=True,
        timeout=10, check=True)
    geometry = dict(line.split("=", 1) for line in result.stdout.splitlines() if "=" in line)
    try:
        width, height = int(geometry["WIDTH"]), int(geometry["HEIGHT"])
    except (KeyError, ValueError) as error:
        raise ValueError(f"could not determine geometry of reader window {window_id}") from error
    if width < 1 or height < 1:
        raise ValueError(f"reader window {window_id} has invalid size {width}x{height}")
    return width, height


def grab(xwd_path: str, display: str, window_id: str, output: Path, name: str):
    """Capture and decode exactly one native reader window."""
    frame_path = output / f"{name}.xwd"
    subprocess.run(
        [xwd_path, "-display", display, "-id", window_id, "-out", str(frame_path)],
        check=True, timeout=30)
    if not frame_path.is_file() or frame_path.stat().st_size == 0:
        raise ValueError(f"window capture produced no evidence: {frame_path}")
    frame = decode_xwd(frame_path)
    png_path = output / f"{name}.png"
    write_png(frame, png_path)
    return frame, png_path


def recognize(tesseract: str, png_path: Path, output: Path, name: str) -> str:
    result = subprocess.run(
        [tesseract, str(png_path), "stdout", "--psm", "6"],
        capture_output=True, text=True, timeout=60, check=False,
        env=dict(os.environ, OMP_THREAD_LIMIT="1"))
    if result.returncode != 0:
        raise ValueError(
            f"Tesseract could not inspect {png_path}: "
            f"{result.stderr.strip() or result.stdout.strip()}")
    text = " ".join(result.stdout.split())
    (output / f"{name}.ocr.txt").write_text(text + "\n")
    return text


def assert_text(name: str, text: str, *fragments: str):
    normalized = "".join(character for character in text.casefold() if character.isalnum())
    missing = [fragment for fragment in fragments
               if "".join(character for character in fragment.casefold()
                          if character.isalnum()) not in normalized]
    if missing:
        raise ValueError(
            f"native window state {name!r} did not render expected text {missing}; "
            f"OCR was: {text!r}")


def capture_state(tools, display: str, window_id: str, output: Path,
                  name: str, *fragments: str) -> XwdFrame:
    subprocess.run([tools["xdotool"], "mousemove", "1590", "1190"],
                   env=display_environment(display), check=True, timeout=10)
    deadline = time.monotonic() + STATE_TIMEOUT
    last_error = ""
    while time.monotonic() < deadline:
        time.sleep(FRAME_SETTLE_SECONDS)
        frame, png_path = grab(tools["xwd"], display, window_id, output, name)
        if not any(frame.rgb):
            continue
        if name.startswith("library-"):
            # Sparse light-on-dark rows need a high-contrast OCR input. Keep the raw capture.
            png_path = output / f"{name}-contrast.png"
            contrast = bytes(255 if i < 120 else 0 for i in range(256))
            write_png(XwdFrame(frame.width, frame.height, frame.rgb.translate(contrast)), png_path)
        text = recognize(tools["tesseract"], png_path, output, name)
        try:
            assert_text(name, text, *fragments)
            return frame
        except ValueError as error:
            last_error = str(error)
    raise ValueError(last_error or
                     f"native window state {name!r} stayed blank for {STATE_TIMEOUT}s")


def reader_controls(frame: XwdFrame) -> XwdFrame:
    # The mark-read label occupies a single row in the bottom fifth.
    height = frame.height // 5
    return XwdFrame(frame.width, height, frame.rgb[-height * frame.width * 3:])


def assert_frame_change(log, name: str, before: XwdFrame, after: XwdFrame):
    difference = frame_difference(before, after)
    log(f"frame difference {name}: {difference:.4%} pixels changed")
    if difference < MIN_FRAME_DIFFERENCE:
        raise ValueError(
            f"native frame did not visibly change for {name}: {difference:.4%} "
            f"is below {MIN_FRAME_DIFFERENCE:.2%}")


def read_store(database: Path):
    """Read and project the persisted event log using a read-only SQLite connection."""
    if not database.is_file():
        raise ValueError(f"reader database missing: {database}")
    uri = database.resolve().as_uri() + "?mode=ro"
    with sqlite3.connect(uri, uri=True, timeout=5) as connection:
        integrity = connection.execute("PRAGMA integrity_check").fetchone()[0]
        if integrity != "ok":
            raise ValueError(f"reader SQLite integrity check failed: {integrity}")
        rows = connection.execute(
            "SELECT e.entry_id, e.title FROM entries e "
            "JOIN editions d USING (edition_id) "
            "ORDER BY d.series COLLATE NOCASE, d.edition_number, e.ordinal, e.entry_id"
        ).fetchall()
        events = connection.execute(
            "SELECT sequence, event_id, entry_id, kind, action, target_event_id "
            "FROM events ORDER BY sequence"
        ).fetchall()

    entries = {
        entry_id: {"title": title, "saved": False, "read": False, "queued": True}
        for entry_id, title in rows
    }
    undone = {target for _, _, _, kind, _, target in events if kind == "undo"}
    history = []
    for sequence, event_id, entry_id, kind, action, target in events:
        history.append({
            "sequence": sequence, "event_id": event_id, "entry_id": entry_id,
            "kind": kind, "action": action, "target_event_id": target,
        })
        if kind != "action" or event_id in undone:
            continue
        state = entries.get(entry_id)
        if state is None:
            raise ValueError(f"event {event_id} refers to missing entry {entry_id}")
        if action == "save":
            state["saved"] = True
            state["queued"] = False
        elif action in ("skip", "more"):
            state["queued"] = False
        elif action == "read":
            state["read"] = True
        elif action == "unread":
            state["read"] = False
        elif action == "unsave":
            state["saved"] = False
        elif action != "open":
            raise ValueError(f"unknown persisted reader action {action!r}")
    return {"entries": entries, "events": history}


def title_entry(store, fragment: str):
    matches = [entry for entry in store["entries"].values()
               if fragment.casefold() in entry["title"].casefold()]
    if len(matches) != 1:
        raise ValueError(
            f"expected one database entry matching {fragment!r}, found {len(matches)}")
    return matches[0]


def assert_event_history(store):
    entries = store["entries"]
    first_id = next((entry_id for entry_id, entry in entries.items()
                     if "Cadillac Desert" in entry["title"]), None)
    second_id = next((entry_id for entry_id, entry in entries.items()
                      if "WEIRDest People" in entry["title"]), None)
    if first_id is None or second_id is None or len(entries) != 6:
        raise ValueError("sample edition is not the expected six-card reader deck")

    events = store["events"]
    expected = [
        ("action", "more", first_id),
        ("action", "open", first_id),
        ("action", "skip", second_id),
        ("undo", None, second_id),
        ("action", "open", second_id),
        ("action", "save", second_id),
        ("action", "read", second_id),
    ]
    actual = [(event["kind"], event["action"], event["entry_id"]) for event in events]
    if actual != expected:
        raise ValueError(f"unexpected persisted reader event history: {actual!r}")
    if events[3]["target_event_id"] != events[2]["event_id"]:
        raise ValueError("Undo did not target the keyboard-skipped card event")

    first = entries[first_id]
    second = entries[second_id]
    remaining = [entry for entry_id, entry in entries.items()
                 if entry_id not in (first_id, second_id)]
    if first != {"title": first["title"], "saved": False, "read": False, "queued": False}:
        raise ValueError(f"More action was not persisted for the first card: {first!r}")
    if second != {"title": second["title"], "saved": True, "read": True, "queued": False}:
        raise ValueError(f"reader Save/Read actions were not persisted: {second!r}")
    if len(remaining) != 4 or not all(entry["queued"] for entry in remaining):
        raise ValueError("unexpected queue state after Undo and reader actions")


def start_reader(binary: Path, environment, log_path: Path):
    with log_path.open("w") as stream:
        return subprocess.Popen(
            [str(binary)], cwd=ROOT, env=environment, stdin=subprocess.DEVNULL,
            stdout=stream, stderr=subprocess.STDOUT, start_new_session=True)


def finish_reader(process, tools, display, window_id, log):
    key(tools["xdotool"], display, window_id, "Escape")
    key(tools["xdotool"], display, window_id, "Escape")
    try:
        process.wait(timeout=20)
    except subprocess.TimeoutExpired as error:
        raise ValueError("reader did not exit after Escape from the Deck") from error
    if process.returncode != 0:
        raise ValueError(
            f"skullfeed reader exited with {process.returncode}\n"
            f"reader.log (last 30 lines):\n{log_tail(log, 30)}")


def run_pointer_smoke(output: Path, tools, binary: Path, display: str, log):
    """Exercise Undo and Open through native pointer events in a clean reader store."""
    data_temp = tempfile.TemporaryDirectory(prefix="skullfeed-pointer-data-")
    data_dir = Path(data_temp.name)
    reader_log = output / "reader-pointer.log"
    process = None
    try:
        environment = display_environment(display, data_dir)
        process = start_reader(binary, environment, reader_log)
        window_id = wait_for_window(tools["xdotool"], display, process, reader_log, log)
        width, height = window_center(tools["xdotool"], display, window_id)
        if (width, height) != (1400, 900):
            raise ValueError(f"pointer smoke window size was {width}x{height}, expected 1400x900")

        deck_start = capture_state(
            tools, display, window_id, output, "pointer-deck-start",
            "cadillac desert", "card 1", "6 in deck")
        click(tools["xdotool"], display, window_id, *pointer_button_center(width, height, "SKIP"))
        deck_skipped = capture_state(
            tools, display, window_id, output, "pointer-deck-after-skip",
            "weirdest people", "5 in deck")
        assert_frame_change(log, "pointer smoke setup Skip", deck_start, deck_skipped)

        undo_position = pointer_button_center(width, height, "UNDO")
        log(f"pointer smoke Undo at window-relative {undo_position}")
        click(tools["xdotool"], display, window_id, *undo_position)
        deck_undo = capture_state(
            tools, display, window_id, output, "pointer-deck-after-undo",
            "cadillac desert", "6 in deck")
        assert_frame_change(log, "pointer Undo restores the skipped card",
                            deck_skipped, deck_undo)
        store = read_store(data_dir / "reader.sqlite3")
        events = store["events"]
        if [(event["kind"], event["action"]) for event in events] != [
                ("action", "skip"), ("undo", None)]:
            raise ValueError(f"pointer click on Undo did not persist Undo: {events!r}")
        if events[1]["target_event_id"] != events[0]["event_id"]:
            raise ValueError("pointer Undo did not target the preceding Skip")
        if not title_entry(store, "Cadillac Desert")["queued"]:
            raise ValueError("pointer Undo did not restore the skipped card to the deck")
        log("verified native pointer Undo activation and persisted Skip target")

        open_position = pointer_button_center(width, height, "OPEN")
        log(f"pointer smoke Open at window-relative {open_position}")
        click(tools["xdotool"], display, window_id, *open_position)
        reader_open = capture_state(
            tools, display, window_id, output, "pointer-reader-open",
            "cadillac desert", "taxpayers", "mark read")
        assert_frame_change(log, "pointer Open opens the current card",
                            deck_undo, reader_open)
        store = read_store(data_dir / "reader.sqlite3")
        events = store["events"]
        if [(event["kind"], event["action"]) for event in events] != [
                ("action", "skip"), ("undo", None), ("action", "open")]:
            raise ValueError(f"pointer click on Open did not persist Open: {events!r}")
        log("verified native pointer Open activation and persisted Open event")

        finish_reader(process, tools, display, window_id, reader_log)
        process = None
    finally:
        if process is not None:
            stop_process(process)
        data_temp.cleanup()


def run_case(output: Path, tools, binary: Path):
    """Drive the native app, assert rendered pages and persisted behavior."""
    xvfb_log = output / "xvfb.log"
    progress_log = output / "progress.log"
    database_evidence = output / "reader.sqlite3"
    data_temp = tempfile.TemporaryDirectory(prefix="skullfeed-window-data-")
    data_dir = Path(data_temp.name)
    xvfb = None
    app = None
    reader_log = output / "reader-first.log"
    restart_log = output / "reader-restart.log"
    with progress_log.open("w") as stream:
        started = time.monotonic()

        def log(message):
            stream.write(f"[native elapsed={time.monotonic() - started:.2f}s] {message}\n")
            stream.flush()

        try:
            server_environment = display_environment("")
            server_environment.pop("DISPLAY", None)
            xvfb, display = start_xvfb(tools["Xvfb"], xvfb_log, server_environment)
            environment = display_environment(display, data_dir)
            log(f"started isolated Xvfb display {display} with lavapipe")
            wait_until(lambda: display_ready(tools["xdotool"], display),
                       "isolated Xvfb display becomes ready", xvfb, log, xvfb_log)

            app = start_reader(binary, environment, reader_log)
            window_id = wait_for_window(tools["xdotool"], display, app, reader_log, log)
            width, height = window_center(tools["xdotool"], display, window_id)
            if (width, height) != (1400, 900):
                raise ValueError(f"reader window size was {width}x{height}, expected 1400x900")
            log(f"opened native reader window {window_id} at {width}x{height}")

            deck_start = capture_state(
                tools, display, window_id, output, "deck-start",
                "cadillac desert", "card 1", "6 in deck")
            key(tools["xdotool"], display, window_id, "Right")
            reader_more = capture_state(
                tools, display, window_id, output, "reader-more",
                "cadillac desert", "a second ledger", "one unit of water")
            assert_frame_change(log, "Deck to deeper Reader", deck_start, reader_more)
            store = read_store(data_dir / "reader.sqlite3")
            if [(event["kind"], event["action"]) for event in store["events"]] != [
                    ("action", "more"), ("action", "open")]:
                raise ValueError(f"keyboard Right did not open the deeper reader: {store['events']!r}")
            title_entry(store, "Cadillac Desert")
            log("verified keyboard Right opened More and persisted More/Open SQLite events")

            key(tools["xdotool"], display, window_id, "Escape")
            deck_after_more = capture_state(
                tools, display, window_id, output, "deck-after-more",
                "joseph henrich", "5 in deck")
            assert_frame_change(log, "Reader Escape returns to next Deck card",
                                reader_more, deck_after_more)

            key(tools["xdotool"], display, window_id, "Left")
            deck_after_skip = capture_state(
                tools, display, window_id, output, "deck-after-keyboard-skip",
                SKIPPED_CARD_TITLE, "4 in deck")
            assert_frame_change(log, "keyboard Left skips current card",
                                deck_after_more, deck_after_skip)
            store = read_store(data_dir / "reader.sqlite3")
            if not any(event["kind"] == "action" and event["action"] == "skip"
                       for event in store["events"]):
                raise ValueError("keyboard Left did not persist a Skip event")

            key(tools["xdotool"], display, window_id, "u")
            deck_after_undo = capture_state(
                tools, display, window_id, output, "deck-after-undo",
                "joseph henrich", "5 in deck")
            assert_frame_change(log, "Undo shortcut restores skipped card",
                                deck_after_skip, deck_after_undo)
            store = read_store(data_dir / "reader.sqlite3")
            if len(store["events"]) != 4 or store["events"][3]["kind"] != "undo":
                raise ValueError("Undo shortcut did not append a persisted Undo event")
            if store["events"][3]["target_event_id"] != store["events"][2]["event_id"]:
                raise ValueError("Undo event did not target the latest keyboard Skip")
            if not title_entry(store, "WEIRDest People")["queued"]:
                raise ValueError("Undo did not restore the skipped card to the deck")
            log("verified Undo event targets Skip and requeues the card in SQLite")

            key(tools["xdotool"], display, window_id, "Return")
            reader_summary = capture_state(
                tools, display, window_id, output, "reader-summary",
                "joseph henrich", "psychology lab", "family ties", "mark read")
            assert_frame_change(log, "Deck to summary Reader", deck_after_undo, reader_summary)

            key(tools["xdotool"], display, window_id, "s")
            reader_saved = capture_state(
                tools, display, window_id, output, "reader-saved",
                "joseph henrich", "unsave", "mark read")
            store = read_store(data_dir / "reader.sqlite3")
            if not title_entry(store, "WEIRDest People")["saved"]:
                raise ValueError("Reader Save shortcut did not persist saved state")

            key(tools["xdotool"], display, window_id, "r")
            reader_read = capture_state(
                tools, display, window_id, output, "reader-marked-read",
                "joseph henrich", "unsave", "mark unread")
            store = read_store(data_dir / "reader.sqlite3")
            if not title_entry(store, "WEIRDest People")["read"]:
                raise ValueError("Reader Mark Read shortcut did not persist read state")
            assert_frame_change(log, "reader Save/Read controls update rendered state",
                                reader_controls(reader_saved), reader_controls(reader_read))

            key(tools["xdotool"], display, window_id, "Escape")
            key(tools["xdotool"], display, window_id, "l")
            library = capture_state(
                tools, display, window_id, output, "library-before-restart",
                "library", "joseph henrich", "saved", "read")
            assert_frame_change(log, "Reader to Library", reader_read, library)
            store = read_store(data_dir / "reader.sqlite3")
            assert_event_history(store)
            (output / "reader-events.json").write_text(
                json.dumps(store, indent=2, sort_keys=True) + "\n")
            log("verified final deck/reader/undo event projection and six imported entries")

            snapshot_before_restart = store
            finish_reader(app, tools, display, window_id, reader_log)
            app = None
            log("first native reader exited normally")

            app = start_reader(binary, environment, restart_log)
            window_id = wait_for_window(tools["xdotool"], display, app, restart_log, log)
            width, height = window_center(tools["xdotool"], display, window_id)
            deck_after_restart = capture_state(
                tools, display, window_id, output, "deck-after-restart",
                SKIPPED_CARD_TITLE, "4 in deck")
            assert_frame_change(log, "native reader state after process restart",
                                deck_after_undo, deck_after_restart)
            key(tools["xdotool"], display, window_id, "l")
            library_after_restart = capture_state(
                tools, display, window_id, output, "library-after-restart",
                "library", "joseph henrich", "saved", "read")
            assert_frame_change(log, "persisted Library survives process restart",
                                deck_after_restart, library_after_restart)
            snapshot_after_restart = read_store(data_dir / "reader.sqlite3")
            if snapshot_after_restart != snapshot_before_restart:
                raise ValueError("reader events or projection changed unexpectedly on restart")
            log("restarted app from the same temporary SKULLFEED_DATA_DIR; Library and SQLite state persisted")

            finish_reader(app, tools, display, window_id, restart_log)
            app = None
            log("restarted native reader exited normally")
            run_pointer_smoke(output, tools, binary, display, log)
        finally:
            for process in (app, xvfb):
                if process is not None:
                    stop_process(process)
            database = data_dir / "reader.sqlite3"
            if database.is_file():
                shutil.copy2(database, database_evidence)
            data_temp.cleanup()


def display_ready(xdo: str, display: str) -> bool:
    result = subprocess.run(
        [xdo, "getdisplaygeometry"], env=display_environment(display),
        capture_output=True, timeout=10, check=False)
    return result.returncode == 0


def search_windows(xdo: str, display: str):
    result = subprocess.run(
        [xdo, "search", "--onlyvisible", "--name", "skullfeed"],
        env=display_environment(display), capture_output=True, text=True,
        timeout=10, check=False)
    if result.returncode != 0:
        return []
    return result.stdout.split()


def wait_for_window(xdo: str, display: str, process, reader_log: Path, log) -> str:
    wait_until(lambda: bool(search_windows(xdo, display)),
               "skullfeed native window appears", process, log, reader_log)
    windows = search_windows(xdo, display)
    if len(windows) != 1:
        raise ValueError(f"expected one visible skullfeed window, found {windows!r}")
    return windows[0]


def wait_until(predicate, label: str, process, log, log_path: Path | None = None):
    """Wait for an observed condition; a dead process fails immediately."""
    deadline = time.monotonic() + APPEARANCE_TIMEOUT
    log(f"wait: {label}")
    while time.monotonic() < deadline:
        if process.poll() is not None:
            tail = log_tail(log_path, 30) if log_path is not None else "(no process log)\n"
            raise ValueError(
                f"process exited with {process.returncode} waiting for {label}\n"
                f"process.log (last 30 lines):\n{tail}")
        try:
            if predicate():
                log(f"ready: {label}")
                return
        except subprocess.CalledProcessError:
            pass
        time.sleep(0.5)
    raise ValueError(f"timed out after {APPEARANCE_TIMEOUT}s waiting for {label}")


def run(args):
    tools, binary = prerequisites()
    output = args.output.resolve()
    if output.exists() and any(output.iterdir()):
        raise ValueError("--output must be empty; previous native evidence is preserved")
    output.mkdir(parents=True, exist_ok=True)
    run_case(output, tools, binary)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        run(args)
    except (ValueError, OSError, sqlite3.Error, subprocess.SubprocessError) as error:
        print(f"Native window acceptance FAILED: {error}", file=sys.stderr)
        return 1
    print(f"Native window acceptance passed: {args.output.resolve()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
