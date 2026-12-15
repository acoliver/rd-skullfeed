#!/usr/bin/env python3
"""Headless Android emulator gate for the Skullfeed reader APK.

Python 3.10+, stdlib only. Boots an AVD named skullfeed, installs the APK,
drives gestures through `adb shell input`, pulls screencap frames into
--output and always kills the emulator on exit. A missing APK, adb or a
boot that never completes fails; nothing is skipped.

The dev box is x86_64 QEMU: the AVD must use a host-native x86_64 system
image (arm64 AVDs are FATAL here). The physical arm64 device stays the
human's final pass per the plan.
"""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

AVD_NAME = "skullfeed"
# Emulator flags that keep this headless and deterministic on CI hosts.
EMU_ARGS = ("-no-window", "-no-audio", "-gpu", "swiftshader_indirect",
            "-no-snapshot", "-wipe-data")
BOOT_TIMEOUT = 600
POLL_INTERVAL = 2.0
PACKAGE = os.environ.get("SKULLFEED_PACKAGE", "com.example.skullfeed")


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


def wait_for_boot(adb, timeout=BOOT_TIMEOUT, *, clock=time.monotonic, sleep=time.sleep,
                  shell=None):
    """Poll sys.boot_completed; raises loudly on timeout or a dead emulator."""
    shell = shell or ([adb, "shell"])
    deadline = clock() + timeout
    while clock() < deadline:
        result = subprocess.run(shell + ["getprop", "sys.boot_completed"],
                                capture_output=True, text=True, timeout=30, check=False)
        if result.returncode == 0 and result.stdout.strip() == "1":
            return
        sleep(POLL_INTERVAL)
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


def boot_emulator(adb, avd=AVD_NAME):
    sdk = Path(adb).parent.parent
    emulator = sdk / "emulator" / "emulator"
    if not emulator.is_file():
        raise ValueError(f"emulator binary missing: {emulator}; install an AVD system "
                         "image and the emulator package; gate NOT verified")
    avd_home = os.environ.get("ANDROID_AVD_HOME")
    if not avd_home:
        raise ValueError("set ANDROID_AVD_HOME to the directory holding the skullfeed AVD; "
                         "gate NOT verified")
    return subprocess.Popen(
        [str(emulator), f"@{avd}", *EMU_ARGS],
        start_new_session=True,
        stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)


def install_apk(adb, apk):
    result = subprocess.run([adb, "install", "-r", "-t", str(apk)],
                            capture_output=True, text=True, timeout=600, check=False)
    if result.returncode != 0:
        raise ValueError(f"adb install failed: {result.stderr.strip() or result.stdout.strip()}")


def tap(adb, x, y):
    subprocess.run([adb, "shell", "input", "tap", str(x), str(y)],
                   capture_output=True, timeout=30, check=True)


def swipe(adb, x1, y1, x2, y2, duration_ms=300):
    subprocess.run([adb, "shell", "input", "swipe", str(x1), str(y1), str(x2), str(y2),
                    str(duration_ms)], capture_output=True, timeout=30, check=True)


def screencap(adb, output, name):
    """Pull one frame; a missing file after pull is a loud failure."""
    remote = "/sdcard/skullfeed_frame.png"
    subprocess.run([adb, "shell", "screencap", "-p", remote],
                   capture_output=True, timeout=60, check=True)
    frame = output / f"{name}.png"
    subprocess.run([adb, "pull", remote, str(frame)], capture_output=True, timeout=60, check=True)
    if not frame.is_file():
        raise ValueError(f"screencap produced no file: {frame}")
    return frame


def drive_gestures(adb, output):
    """Stage-0 smoke gestures. TODO(stage 1): real deck/reader interactions."""
    tap(adb, 540, 960)
    swipe(adb, 540, 900, 540, 300)
    screencap(adb, output, "after-gestures")


def run(args):
    adb = find_adb()
    apk = validate_apk(args.apk)
    output = args.output.resolve()
    if output.exists() and any(output.iterdir()):
        raise ValueError("--output must be empty; previous emulator evidence is preserved")
    output.mkdir(parents=True, exist_ok=True)
    emulator_process = boot_emulator(adb)
    try:
        wait_for_boot(adb)
        install_apk(adb, apk)
        drive_gestures(adb, output)
    finally:
        kill_emulator(emulator_process)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--apk", type=Path, required=True,
                        help="path to the built Skullfeed APK")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        run(args)
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        print(f"Emulator gate FAILED: {error}", file=sys.stderr)
        return 1
    print(f"Emulator gate passed: {args.output.resolve()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())