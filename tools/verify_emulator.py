#!/usr/bin/env python3
"""Headless Android emulator gate for the Skullfeed reader APK.

Python 3.10+, stdlib only. Boots an AVD named skullfeed in read-only mode,
installs and launches the explicitly named app component, then runs reader
assertions. The reserved emulator port is selected explicitly so attached
devices can never be used accidentally. The emulator is killed on exit.

The dev box is x86_64 QEMU: the AVD must use a host-native x86_64 system
image (arm64 AVDs are FATAL here). The physical arm64 device stays the
human's final pass per the plan.
"""
from __future__ import annotations

import argparse
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import time
import xml.etree.ElementTree as ET
from pathlib import Path

AVD_NAME = "skullfeed"
EMULATOR_PORT = int(os.environ.get("SKULLFEED_EMULATOR_PORT", "5554"))
if EMULATOR_PORT not in range(5554, 5683, 2):
    raise ValueError("Use an even emulator console port from 5554 through 5682")
EMULATOR_MEMORY_MB = 2048
EMULATOR_CORES = 2
SCREEN_SIZE = "540x960"
RUN_TIMEOUT = 420
# Read-only mode keeps emulator writes temporary; no user data is wiped.
EMU_ARGS = ("-no-window", "-no-audio", "-gpu", "swiftshader_indirect",
            "-no-snapshot", "-read-only")
BOOT_TIMEOUT = 210
POLL_INTERVAL = 2.0
ADB_TIMEOUT = 15
OCR_TIMEOUT = 15
UI_TIMEOUT = 10
UI_DUMP_TIMEOUT = 10
UI_POLL_INTERVAL = 1.0
STARTUP_TIMEOUT = 60
STARTUP_POLL_INTERVAL = 2.0
PACKAGE_NAME = "org.acoliver.skullfeed"


def bounded_timeout(maximum, deadline=None, *, clock=time.monotonic):
    """Keep each blocking operation within the remaining single-run budget."""
    if deadline is None:
        return maximum
    remaining = deadline - clock()
    if remaining <= 0:
        raise ValueError(f"emulator run exceeded {RUN_TIMEOUT}s; gate NOT verified")
    return min(maximum, remaining)


def find_adb():
    """Locate adb under ANDROID_HOME; a missing SDK fails, never skips."""
    home = os.environ.get("ANDROID_HOME", "")
    adb = Path(home) / "platform-tools" / "adb" if home else Path("")
    if not adb.is_file():
        raise ValueError(
            f"adb not found under ANDROID_HOME={home or '(unset)'}; "
            "install the Android SDK platform-tools and set ANDROID_HOME; "
            "emulator gate NOT verified")
    return str(adb)


def validate_apk(path):
    if not path.is_file():
        raise ValueError(f"APK missing: {path}; build the app first "
                         "(stage 0 has no APK); emulator gate NOT verified")
    return path.resolve()


def validate_component(component):
    """Require a fully specified package/activity component for Skullfeed."""
    if (not component or component.strip() != component or "/" not in component
            or not all(component.split("/", maxsplit=1)) or any(c.isspace() for c in component)):
        raise ValueError("--component must be an explicit package/activity component")
    return component


def adb_command(adb, *arguments, port=EMULATOR_PORT):
    """Build every adb command with an explicit emulator serial selector."""
    return [adb, "-s", f"emulator-{port}", *arguments]


def ensure_ports_available(port=EMULATOR_PORT):
    """Fail closed if either port in the emulator console/adb pair is occupied."""
    for reserved_port in (port, port + 1):
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
            try:
                listener.bind(("127.0.0.1", reserved_port))
            except OSError as error:
                raise ValueError(
                    f"reserved emulator port {reserved_port} is occupied; "
                    "refusing to connect to an existing device") from error


def _ensure_emulator_alive(process):
    if process is not None:
        exit_code = process.poll()
        if exit_code is not None:
            raise ValueError(f"emulator exited unexpectedly with status {exit_code}")


def wait_for_boot(adb, timeout=BOOT_TIMEOUT, *, clock=time.monotonic, sleep=time.sleep,
                  process=None, port=EMULATOR_PORT, run_deadline=None):
    """Poll sys.boot_completed; raises loudly on timeout or a dead emulator."""
    deadline = clock() + timeout
    if run_deadline is not None:
        deadline = min(deadline, run_deadline)
    while clock() < deadline:
        _ensure_emulator_alive(process)
        result = subprocess.run(
            adb_command(adb, "shell", "getprop", "sys.boot_completed", port=port),
            capture_output=True, text=True,
            timeout=bounded_timeout(ADB_TIMEOUT, run_deadline, clock=clock), check=False)
        _ensure_emulator_alive(process)
        if result.returncode == 0 and result.stdout.strip() == "1":
            return
        sleep(POLL_INTERVAL)
    _ensure_emulator_alive(process)
    raise ValueError(f"emulator did not boot within {timeout}s; gate NOT verified")


def kill_emulator(process):
    """Terminate the emulator group; escalate to SIGKILL if it lingers."""
    if process is None or process.poll() is not None:
        return
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    try:
        process.wait(timeout=10)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait(timeout=10)


def boot_emulator(adb, avd=AVD_NAME, port=EMULATOR_PORT):
    sdk = Path(adb).parent.parent
    emulator = sdk / "emulator" / "emulator"
    if not emulator.is_file():
        raise ValueError(f"emulator binary missing: {emulator}; install an AVD system "
                         "image and the emulator package; gate NOT verified")
    avd_home = os.environ.get("ANDROID_AVD_HOME")
    if not avd_home:
        raise ValueError("set ANDROID_AVD_HOME to the directory holding the skullfeed AVD; "
                         "gate NOT verified")
    ensure_ports_available(port)
    return subprocess.Popen(
        [str(emulator), f"@{avd}", "-port", str(port),
         "-memory", str(EMULATOR_MEMORY_MB), "-cores", str(EMULATOR_CORES), *EMU_ARGS],
        start_new_session=True,
        stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)


def set_screen_size(adb, size=SCREEN_SIZE, port=EMULATOR_PORT, run_deadline=None):
    """Reduce rendering and System UI load on the disposable AVD before launch."""
    subprocess.run(adb_command(adb, "shell", "wm", "size", size, port=port),
                   capture_output=True, timeout=bounded_timeout(ADB_TIMEOUT, run_deadline),
                   check=True)


def install_apk(adb, apk, port=EMULATOR_PORT, run_deadline=None):
    result = subprocess.run(
        adb_command(adb, "install", "-r", "-t", str(apk), port=port),
        capture_output=True, text=True, timeout=bounded_timeout(180, run_deadline), check=False)
    if result.returncode != 0:
        raise ValueError(f"adb install failed: {result.stderr.strip() or result.stdout.strip()}")


def launch_app(adb, component, port=EMULATOR_PORT, run_deadline=None):
    component = validate_component(component)
    subprocess.run(adb_command(adb, "shell", "am", "start", "-n", component, port=port),
                   capture_output=True, text=True,
                   timeout=bounded_timeout(ADB_TIMEOUT, run_deadline), check=True)


def tap(adb, x, y, port=EMULATOR_PORT, run_deadline=None):
    subprocess.run(adb_command(adb, "shell", "input", "tap", str(x), str(y), port=port),
                   capture_output=True, timeout=bounded_timeout(ADB_TIMEOUT, run_deadline),
                   check=True)


def swipe(adb, x1, y1, x2, y2, duration_ms=300, port=EMULATOR_PORT, run_deadline=None):
    subprocess.run(adb_command(
        adb, "shell", "input", "swipe", str(x1), str(y1), str(x2), str(y2),
        str(duration_ms), port=port),
        capture_output=True, timeout=bounded_timeout(ADB_TIMEOUT, run_deadline), check=True)


def screencap(adb, output, name, port=EMULATOR_PORT, run_deadline=None):
    """Pull one frame; a missing file after pull is a loud failure."""
    operation_deadline = time.monotonic() + bounded_timeout(ADB_TIMEOUT, run_deadline)
    remote = "/sdcard/skullfeed_frame.png"
    subprocess.run(adb_command(adb, "shell", "screencap", "-p", remote, port=port),
                   capture_output=True,
                   timeout=bounded_timeout(ADB_TIMEOUT, operation_deadline), check=True)
    frame = output / f"{name}.png"
    subprocess.run(adb_command(adb, "pull", remote, str(frame), port=port),
                   capture_output=True,
                   timeout=bounded_timeout(ADB_TIMEOUT, operation_deadline), check=True)
    if not frame.is_file():
        raise ValueError(f"screencap produced no file: {frame}")
    return frame


def dump_logcat(adb, output, port=EMULATOR_PORT, run_deadline=None):
    """Preserve emulator-side diagnostics when a real UI assertion fails."""
    result = subprocess.run(
        adb_command(adb, "logcat", "-d", "-v", "threadtime", port=port),
        capture_output=True,
        timeout=bounded_timeout(ADB_TIMEOUT, run_deadline), check=False)
    if result.returncode != 0:
        raise ValueError(f"could not collect emulator logcat: {result.stderr.decode(errors='replace').strip()}")
    (output / "logcat.txt").write_bytes(result.stdout)


def clear_app_data(adb, package=PACKAGE_NAME, port=EMULATOR_PORT, run_deadline=None):
    """Reset only the Skullfeed package inside the disposable emulator instance."""
    result = subprocess.run(
        adb_command(adb, "shell", "pm", "clear", package, port=port),
        capture_output=True, text=True,
        timeout=bounded_timeout(ADB_TIMEOUT, run_deadline), check=True)
    if result.stdout.strip() != "Success":
        raise ValueError(f"could not reset {package} app data: {result.stdout.strip()}")


def recognize_screenshot(screenshot, output, name, run_deadline=None, *, psm="3"):
    """Record Tesseract's text from a captured Android screen."""
    tesseract = shutil.which("tesseract")
    if not tesseract:
        raise ValueError("tesseract is required for Android startup OCR; gate NOT verified")
    result = subprocess.run(
        [tesseract, str(screenshot), "stdout", "--psm", psm],
        capture_output=True, text=True, timeout=bounded_timeout(OCR_TIMEOUT, run_deadline),
        check=False, env=dict(os.environ, OMP_THREAD_LIMIT="1"))
    if result.returncode != 0:
        raise ValueError(
            f"Tesseract could not inspect {screenshot}: "
            f"{result.stderr.strip() or result.stdout.strip()}")
    text = " ".join(result.stdout.split())
    (output / f"{name}.ocr.txt").write_text(text + "\n", encoding="utf-8")
    print(f"Android OCR visible content ({name}): {text or '(no text recognized)'}")
    return text


def dump_ui(adb, output, name, port=EMULATOR_PORT, timeout=UI_DUMP_TIMEOUT,
            run_deadline=None):
    """Save an accessibility hierarchy pulled from the explicitly selected emulator."""
    operation_deadline = time.monotonic() + bounded_timeout(timeout, run_deadline)
    remote = f"/sdcard/skullfeed_{name}.xml"
    result = subprocess.run(
        adb_command(adb, "shell", "uiautomator", "dump", "--compressed", remote, port=port),
        capture_output=True, text=True,
        timeout=bounded_timeout(timeout, operation_deadline), check=False)
    if result.returncode != 0:
        raise ValueError(f"uiautomator dump failed: {result.stderr.strip() or result.stdout.strip()}")
    result = subprocess.run(
        adb_command(adb, "exec-out", "cat", remote, port=port),
        capture_output=True, timeout=bounded_timeout(timeout, operation_deadline), check=False)
    if result.returncode != 0:
        raise ValueError(f"could not read UI hierarchy: {result.stderr.decode(errors='replace').strip()}")
    xml = result.stdout.decode("utf-8", errors="replace")
    try:
        hierarchy = ET.fromstring(xml)
    except ET.ParseError as error:
        raise ValueError(f"invalid UI hierarchy from emulator: {error}") from error
    (output / f"{name}.xml").write_text(xml, encoding="utf-8")
    return hierarchy


def visible_ui_text(hierarchy):
    return [
        value.strip()
        for node in hierarchy.iter()
        for value in (node.attrib.get("text", ""), node.attrib.get("content-desc", ""))
        if value.strip()
    ]


def assert_ui_contains(hierarchy, expected, state):
    """Require each expected label to be present in the emulator's visible UI tree."""
    visible_text = visible_ui_text(hierarchy)
    missing = [
        item for item in expected
        if not any(item.casefold() in value.casefold() for value in visible_text)
    ]
    if missing:
        raise ValueError(
            f"{state} missing expected UI text {missing!r}; visible labels: {visible_text!r}")


def assert_ui_excludes(hierarchy, unexpected, state):
    """Require state-changing actions to remove specified labels from the visible tree."""
    visible_text = visible_ui_text(hierarchy)
    present = [
        item for item in unexpected
        if any(item.casefold() in value.casefold() for value in visible_text)
    ]
    if present:
        raise ValueError(
            f"{state} still contains unexpected UI text {present!r}; "
            f"visible labels: {visible_text!r}")


def normalized_text(text):
    return "".join(character for character in text.casefold() if character.isalnum())


def assert_ocr_contains(text, expected, state):
    normalized = normalized_text(text)
    missing = [item for item in expected if normalized_text(item) not in normalized]
    if missing:
        raise ValueError(f"{state} missing visible OCR text {missing!r}; OCR was: {text!r}")


def diagnose_startup(adb, output, port=EMULATOR_PORT, run_deadline=None, *,
                     timeout=None, poll_interval=None, clock=time.monotonic,
                     sleep=time.sleep):
    """Poll screenshots for the startup deck before checking accessibility."""
    timeout = STARTUP_TIMEOUT if timeout is None else timeout
    poll_interval = STARTUP_POLL_INTERVAL if poll_interval is None else poll_interval
    deadline = clock() + timeout
    if run_deadline is not None:
        deadline = min(deadline, run_deadline)

    expected_ocr = ["SKULLFEED", "Cadillac Desert", "OPEN SUMMARY"]
    initial_screenshot = screencap(
        adb, output, "startup", port=port, run_deadline=deadline)
    last_screenshot = initial_screenshot
    last_ocr_text = ""
    last_ocr_error = None
    screenshot_name = "startup"

    while True:
        last_ocr_text = recognize_screenshot(
            last_screenshot, output, screenshot_name, deadline)
        if clock() >= deadline:
            last_ocr_error = ValueError("startup OCR completed after its deadline")
            break
        try:
            assert_ocr_contains(last_ocr_text, expected_ocr, "startup screen")
            last_ocr_error = None
            break
        except ValueError as error:
            last_ocr_error = error
            if "systemuiisntresponding" in normalized_text(last_ocr_text):
                dialog = dump_ui(adb, output, "system_ui", port=port, run_deadline=deadline)
                if any(node.get("text") == "System UI isn't responding" for node in dialog.iter()):
                    tap_visible_text(adb, dialog, "Wait", port=port, run_deadline=deadline)

        remaining = deadline - clock()
        if remaining <= 0:
            break
        sleep(min(poll_interval, remaining))
        if deadline - clock() <= 0:
            break
        screenshot_name = "startup_last"
        last_screenshot = screencap(
            adb, output, screenshot_name, port=port, run_deadline=deadline)

    if last_ocr_error is not None:
        raise ValueError(
            f"timed out waiting for startup deck OCR; initial screenshot: "
            f"{initial_screenshot}; last screenshot: {last_screenshot}; "
            f"OCR visible content: {last_ocr_text!r}; {last_ocr_error}") from last_ocr_error

    hierarchy = None
    try:
        hierarchy = dump_ui(adb, output, "startup", port=port, run_deadline=run_deadline)
        assert_ui_contains(
            hierarchy, ["SKULLFEED", "Cadillac Desert - Marc Reisner (1986)",
                        "If taxpayers cover the dam", "[ OPEN SUMMARY ]"],
            "startup deck")
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        raise ValueError(
            f"startup diagnostics failed; initial screenshot: {initial_screenshot}; "
            f"last screenshot: {last_screenshot}; OCR visible content: "
            f"{last_ocr_text!r}; accessibility check failed: {error}") from error
    return hierarchy


def tap_visible_text(adb, hierarchy, label, port=EMULATOR_PORT, run_deadline=None):
    """Tap the center of one accessible node with the exact visible label."""
    matches = [
        node for node in hierarchy.iter()
        if label in (node.attrib.get("text", ""), node.attrib.get("content-desc", ""))
    ]
    if len(matches) != 1:
        raise ValueError(f"expected one accessible node labeled {label!r}, found {len(matches)}")
    bounds = re.fullmatch(r"\[(\d+),(\d+)\]\[(\d+),(\d+)\]",
                          matches[0].attrib.get("bounds", ""))
    if bounds is None:
        raise ValueError(f"accessible node {label!r} has no valid screen bounds")
    left, top, right, bottom = (int(value) for value in bounds.groups())
    if right <= left or bottom <= top:
        raise ValueError(f"accessible node {label!r} has empty screen bounds")
    tap(adb, (left + right) // 2, (top + bottom) // 2, port=port,
        run_deadline=run_deadline)


def wait_for_ui(adb, output, name, expected, state, timeout=UI_TIMEOUT, *,
                clock=time.monotonic, sleep=time.sleep, port=EMULATOR_PORT,
                run_deadline=None):
    """Wait briefly for an accessible state without exceeding the run budget."""
    deadline = clock() + timeout
    if run_deadline is not None:
        deadline = min(deadline, run_deadline)
    last_error = None
    while True:
        remaining = deadline - clock()
        if remaining <= 0:
            raise ValueError(f"timed out waiting for {state}: {last_error}") from last_error
        hierarchy = dump_ui(
            adb, output, name, port=port, timeout=min(UI_DUMP_TIMEOUT, remaining),
            run_deadline=deadline)
        if any(node.attrib.get("text") == "System UI isn't responding"
               for node in hierarchy.iter()):
            tap_visible_text(adb, hierarchy, "Wait", port=port, run_deadline=deadline)
            last_error = ValueError("Android System UI is not responding; requested wait")
        else:
            try:
                assert_ui_contains(hierarchy, expected, state)
                return hierarchy
            except ValueError as error:
                last_error = error
        remaining = deadline - clock()
        if remaining <= 0:
            raise ValueError(f"timed out waiting for {state}: {last_error}") from last_error
        sleep(min(UI_POLL_INTERVAL, remaining))


def drive_gestures(adb, output, port=EMULATOR_PORT, run_deadline=None):
    """Check startup, save one idea, and verify it leaves Deck but appears in Library."""
    initial = diagnose_startup(adb, output, port=port, run_deadline=run_deadline)

    tap_visible_text(adb, initial, "[ OPEN SUMMARY ]", port=port,
                     run_deadline=run_deadline)
    reader = wait_for_ui(
        adb, output, "reader", ["SUMMARY", "Cadillac Desert - Marc Reisner (1986)",
                                 "If taxpayers cover the dam", "[ SAVE ]"],
        "reader summary", port=port, run_deadline=run_deadline)
    screencap(adb, output, "reader", port=port, run_deadline=run_deadline)

    tap_visible_text(adb, reader, "[ SAVE ]", port=port, run_deadline=run_deadline)
    saved = wait_for_ui(
        adb, output, "saved", ["[ UNSAVE ]", "Cadillac Desert - Marc Reisner (1986)"],
        "saved reader", port=port, run_deadline=run_deadline)
    screencap(adb, output, "saved", port=port, run_deadline=run_deadline)

    tap_visible_text(adb, saved, "[ BACK ]", port=port, run_deadline=run_deadline)
    deck = wait_for_ui(
        adb, output, "deck_after_save", ["The WEIRDest People in the World",
                                         "[ OPEN SUMMARY ]", "[ LIBRARY ]"],
        "deck after save", port=port, run_deadline=run_deadline)
    assert_ui_excludes(deck, ["Cadillac Desert"], "deck after save")
    screencap(adb, output, "deck_after_save", port=port, run_deadline=run_deadline)

    tap_visible_text(adb, deck, "[ LIBRARY ]", port=port, run_deadline=run_deadline)
    library = wait_for_ui(
        adb, output, "library", ["LIBRARY", "1 IDEAS", "Cadillac Desert - Marc Reisner (1986)"],
        "saved library", port=port, run_deadline=run_deadline)
    screencap(adb, output, "library", port=port, run_deadline=run_deadline)



def run(args):
    adb = find_adb()
    apk = validate_apk(args.apk)
    component = validate_component(args.component)
    output = args.output.resolve()
    if output.exists() and any(output.iterdir()):
        raise ValueError("--output must be empty; previous emulator evidence is preserved")
    output.mkdir(parents=True, exist_ok=True)
    run_deadline = time.monotonic() + RUN_TIMEOUT
    emulator_process = boot_emulator(adb)
    try:
        wait_for_boot(adb, timeout=BOOT_TIMEOUT, process=emulator_process,
                      run_deadline=run_deadline)
        _ensure_emulator_alive(emulator_process)
        set_screen_size(adb, run_deadline=run_deadline)
        install_apk(adb, apk, run_deadline=run_deadline)
        _ensure_emulator_alive(emulator_process)
        clear_app_data(adb, component.split("/", maxsplit=1)[0],
                       run_deadline=run_deadline)
        launch_app(adb, component, run_deadline=run_deadline)
        _ensure_emulator_alive(emulator_process)
        drive_gestures(adb, output, run_deadline=run_deadline)
    except Exception:
        try:
            dump_logcat(adb, output, run_deadline=run_deadline)
        except Exception as log_error:
            print(f"Could not preserve emulator logcat: {log_error}", file=sys.stderr)
        raise
    finally:
        kill_emulator(emulator_process)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--apk", type=Path, required=True,
                        help="path to the built Skullfeed APK")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--component", required=True,
                        help="explicit Skullfeed package/activity, e.g. com.example.skullfeed/.MainActivity")
    args = parser.parse_args()
    try:
        run(args)
    except (ValueError, OSError, subprocess.SubprocessError, NotImplementedError) as error:
        print(f"Emulator gate FAILED: {error}", file=sys.stderr)
        return 1
    print(f"Emulator gate passed: {args.output.resolve()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
