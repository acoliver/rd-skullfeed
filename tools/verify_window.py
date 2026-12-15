#!/usr/bin/env python3
"""Run the Skullfeed reader on an isolated Xvfb display with real injected input.

Python 3.10+, stdlib only. Missing Xvfb/xdotool fails, never skips: a logged
command alone proves nothing, only captured frames and injected input count.
Stage-0 skeleton: process, display, input-injection and capture scaffolding
work; the scene-driving script is a marked TODO hook.
"""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
SCREEN = "1600x1200x24"
# First server number leaves room for a developer's own displays below :100.
FIRST_DISPLAY = 100
# Bounded so a broken X server cannot spin the scan forever.
DISPLAY_SCAN_LIMIT = 100
APPEARANCE_TIMEOUT = 180
FRAME_INTERVAL_SECONDS = 0.5


def display_in_use(display, xdo):
    """True when something already listens on this display number.

    Probing by starting an Xvfb would kill whatever runs there, so we never
    do that; a connect-only xdotool probe is safe.
    """
    probe = subprocess.run([xdo, "display", display, "getdisplaygeometry"],
                           capture_output=True, timeout=10, check=False)
    return probe.returncode == 0


def find_free_display(xdo, first=FIRST_DISPLAY):
    """Reserve the first display number nothing currently holds."""
    for number in range(first, first + DISPLAY_SCAN_LIMIT):
        display = f":{number}"
        if not display_in_use(display, xdo):
            return display
    raise ValueError(
        f"no free Xvfb display in :{first}-:{first + DISPLAY_SCAN_LIMIT - 1}; "
        "window acceptance NOT verified")


def prerequisites():
    tools = {}
    for tool in ("Xvfb", "xvfb-run", "xdotool", "import"):
        executable = shutil.which(tool)
        if not executable:
            # "import" ships with x11-apps; name the packages so the fix is one command.
            raise ValueError(
                f"required window prerequisite missing: {tool}; "
                "install xvfb, xdotool and x11-apps (e.g. sudo apt-get install xvfb xdotool x11-apps); "
                "window acceptance NOT verified")
        tools[tool] = executable
    binary = ROOT / "target" / "debug" / "skullfeed"
    if not binary.is_file():
        raise ValueError("skullfeed binary missing; first run cargo xtask build")
    return tools, binary.resolve()


def log_tail(path, count):
    from collections import deque
    if not path.is_file():
        return "(log not created)\n"
    with path.open(errors="replace") as stream:
        return "".join(deque(stream, maxlen=count)) or "(log is empty)\n"


def click(xdo, display, x, y):
    """Inject a real pointer click through the focused window."""
    subprocess.run([xdo, "mousemove", "--sync", "--window", display, str(x), str(y)],
                   check=True, timeout=10)
    subprocess.run([xdo, "click", "--window", display, "1"], check=True, timeout=10)


def key(xdo, display, *keysyms):
    """Inject real key events through the focused window."""
    subprocess.run([xdo, "key", "--sync", "--window", display, *keysyms],
                   check=True, timeout=10)


def grab(xdotool_path, image_path, output, name):
    """Capture one window frame into the evidence directory."""
    frame = output / f"{name}.png"
    subprocess.run([xdotool_path, "getwindowgeometry", "--shell"], check=True, timeout=10,
                   stdout=subprocess.DEVNULL)
    subprocess.run([image_path, "-window", "root", str(frame)], check=True, timeout=30)
    if not frame.is_file():
        raise ValueError(f"frame capture produced no file: {frame}")
    return frame


def run_case(output, tools, binary):
    """Drive one case end to end: display, binary, injected input, frames."""
    display = find_free_display(tools["xdotool"])
    output.mkdir(parents=True, exist_ok=True)
    progress_log = output / "progress.log"
    xvfb_log = output / "xvfb.log"
    environment = dict(os.environ, DISPLAY=display)
    with progress_log.open("w") as stream:
        def log(message):
            stream.write(f"[window elapsed={time.monotonic() - started:.2f}s] {message}\n")
            stream.flush()

        started = time.monotonic()
        xvfb = subprocess.Popen(
            [tools["Xvfb"], display, "-screen", "0", SCREEN, "-nolisten tcp"],
            cwd=ROOT, env=environment, stdout=xvfb_log.open("w"), stderr=subprocess.STDOUT,
            start_new_session=True)
        app = None
        try:
            wait_until(lambda: window_exists(tools["xdotool"], display),
                       "skullfeed window appears", xvfb, log)
            app = subprocess.Popen([str(binary)], cwd=ROOT, env=environment,
                                   start_new_session=True,
                                   stdout=xvfb_log.open("a", buffering=1), stderr=subprocess.STDOUT)
            window = find_window(tools["xdotool"], display)
            log(f"ready: skullfeed window {window}")
            # TODO(stage 1): replace with the real scene script -- tap the first card,
            # swipe, open the reader -- judged on captured frames and state readback.
            click(tools["xdotool"], window, 800, 600)
            log("injected: center click")
            key(tools["xdotool"], window, "Right", "Escape")
            log("injected: Right Escape")
            grab(tools["xdotool"], tools["import"], output, "after-input")
            log("captured: after-input.png")
        finally:
            for process in (app, xvfb):
                if process is not None:
                    try:
                        os.killpg(process.pid, signal.SIGTERM)
                    except ProcessLookupError:
                        pass
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        os.killpg(process.pid, signal.SIGKILL)
                        process.wait(timeout=5)
        if app is not None and app.poll() not in (0, None):
            raise ValueError(
                f"skullfeed exited with {app.returncode} under Xvfb\n"
                f"progress.log (last 20 lines):\n{log_tail(progress_log, 20)}"
                f"xvfb.log (last 20 lines):\n{log_tail(xvfb_log, 20)}")


def window_exists(xdo, display):
    return bool(search_windows(xdo, display))


def find_window(xdo, display):
    windows = search_windows(xdo, display)
    if not windows:
        raise ValueError("no skullfeed window found")
    return windows[0]


def search_windows(xdo, display):
    result = subprocess.run([xdo, "search", "--display", display, "--name", "skullfeed"],
                            capture_output=True, text=True, timeout=10, check=False)
    if result.returncode != 0:
        return []
    return result.stdout.split()


def wait_until(predicate, label, process, log):
    """Wait for a predicate; a dead process fails immediately with its log tails."""
    deadline = time.monotonic() + APPEARANCE_TIMEOUT
    log(f"wait: {label}")
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise ValueError(
                f"process exited with {process.returncode} waiting for {label}")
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
        raise ValueError("--output must be empty; previous window evidence is preserved")
    output.mkdir(parents=True, exist_ok=True)
    run_case(output, tools, binary)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        run(args)
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        print(f"Window acceptance FAILED: {error}", file=sys.stderr)
        return 1
    print(f"Window acceptance passed: {args.output.resolve()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())