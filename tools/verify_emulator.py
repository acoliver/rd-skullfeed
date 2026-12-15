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
from pathlib import Path
import signal
import socket
import subprocess
import sys
import time

AVD_NAME = "skullfeed"
EMULATOR_PORT = 5554
# Read-only mode keeps emulator writes temporary; no user data is wiped.
EMU_ARGS = ("-no-window", "-no-audio", "-gpu", "swiftshader_indirect",
            "-no-snapshot", "-read-only")
BOOT_TIMEOUT = 600
POLL_INTERVAL = 2.0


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
                  process=None, port=EMULATOR_PORT):
    """Poll sys.boot_completed; raises loudly on timeout or a dead emulator."""
    deadline = clock() + timeout
    while clock() < deadline:
        _ensure_emulator_alive(process)
        result = subprocess.run(
            adb_command(adb, "shell", "getprop", "sys.boot_completed", port=port),
            capture_output=True, text=True, timeout=30, check=False)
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
        [str(emulator), f"@{avd}", "-port", str(port), *EMU_ARGS],
        start_new_session=True,
        stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)


def install_apk(adb, apk, port=EMULATOR_PORT):
    result = subprocess.run(
        adb_command(adb, "install", "-r", "-t", str(apk), port=port),
        capture_output=True, text=True, timeout=600, check=False)
    if result.returncode != 0:
        raise ValueError(f"adb install failed: {result.stderr.strip() or result.stdout.strip()}")


def launch_app(adb, component, port=EMULATOR_PORT):
    component = validate_component(component)
    subprocess.run(adb_command(adb, "shell", "am", "start", "-n", component, port=port),
                   capture_output=True, text=True, timeout=60, check=True)


def tap(adb, x, y, port=EMULATOR_PORT):
    subprocess.run(adb_command(adb, "shell", "input", "tap", str(x), str(y), port=port),
                   capture_output=True, timeout=30, check=True)


def swipe(adb, x1, y1, x2, y2, duration_ms=300, port=EMULATOR_PORT):
    subprocess.run(adb_command(
        adb, "shell", "input", "swipe", str(x1), str(y1), str(x2), str(y2),
        str(duration_ms), port=port), capture_output=True, timeout=30, check=True)


def screencap(adb, output, name, port=EMULATOR_PORT):
    """Pull one frame; a missing file after pull is a loud failure."""
    remote = "/sdcard/skullfeed_frame.png"
    subprocess.run(adb_command(adb, "shell", "screencap", "-p", remote, port=port),
                   capture_output=True, timeout=60, check=True)
    frame = output / f"{name}.png"
    subprocess.run(adb_command(adb, "pull", remote, str(frame), port=port),
                   capture_output=True, timeout=60, check=True)
    if not frame.is_file():
        raise ValueError(f"screencap produced no file: {frame}")
    return frame


def drive_gestures(adb, output):
    """The reader gate stays red until real reader assertions are implemented."""
    raise NotImplementedError(
        "reader assertions are not implemented; launcher screenshots cannot verify Skullfeed")


def run(args):
    adb = find_adb()
    apk = validate_apk(args.apk)
    component = validate_component(args.component)
    output = args.output.resolve()
    if output.exists() and any(output.iterdir()):
        raise ValueError("--output must be empty; previous emulator evidence is preserved")
    output.mkdir(parents=True, exist_ok=True)
    emulator_process = boot_emulator(adb)
    try:
        wait_for_boot(adb, process=emulator_process)
        _ensure_emulator_alive(emulator_process)
        install_apk(adb, apk)
        _ensure_emulator_alive(emulator_process)
        launch_app(adb, component)
        _ensure_emulator_alive(emulator_process)
        drive_gestures(adb, output)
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
