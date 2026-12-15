#!/usr/bin/env python3
"""Run the Skullfeed reader on an isolated Xvfb display with real injected input.

Python 3.10+, stdlib only. Missing Xvfb/xdotool/xwd or a missing reader window
fails, never skips: only a captured reader window and injected input count.
"""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import select
import shutil
import signal
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
SCREEN = "1600x1200x24"
DISPLAY_START_TIMEOUT = 10
APPEARANCE_TIMEOUT = 180


def prerequisites():
    tools = {}
    for tool in ("Xvfb", "xdotool", "xwd"):
        executable = shutil.which(tool)
        if not executable:
            raise ValueError(
                f"required window prerequisite missing: {tool}; "
                "install xvfb, xdotool and x11-apps (for xwd); "
                "window acceptance NOT verified")
        tools[tool] = executable
    binary = ROOT / "target" / "debug" / "skullfeed"
    if not binary.is_file():
        raise ValueError(
            "skullfeed reader binary missing; first run cargo xtask build; "
            "window acceptance NOT verified")
    return tools, binary.resolve()


def log_tail(path, count):
    from collections import deque
    if not path.is_file():
        return "(log not created)\n"
    with path.open(errors="replace") as stream:
        return "".join(deque(stream, maxlen=count)) or "(log is empty)\n"


def start_xvfb(xvfb_path, log_path, environment):
    """Start a private X server and let it atomically allocate its display."""
    read_fd, write_fd = os.pipe()
    process = None
    try:
        with log_path.open("w") as log:
            process = subprocess.Popen(
                [xvfb_path, "-displayfd", str(write_fd), "-screen", "0", SCREEN,
                 "-nolisten", "tcp"],
                cwd=ROOT, env=environment, stdin=subprocess.DEVNULL,
                stdout=log, stderr=subprocess.STDOUT, pass_fds=(write_fd,),
                start_new_session=True)
        os.close(write_fd)
        write_fd = None
        readable, _, _ = select.select([read_fd], [], [], DISPLAY_START_TIMEOUT)
        if not readable:
            raise ValueError(
                f"Xvfb did not allocate an isolated display within {DISPLAY_START_TIMEOUT}s\n"
                f"xvfb.log (last 20 lines):\n{log_tail(log_path, 20)}")
        response = os.read(read_fd, 64).decode("ascii", errors="replace").strip()
        if not response.isdecimal():
            raise ValueError(
                f"Xvfb returned invalid display number {response!r}\n"
                f"xvfb.log (last 20 lines):\n{log_tail(log_path, 20)}")
        return process, f":{response}"
    except BaseException:
        if process is not None:
            stop_process(process)
        raise
    finally:
        os.close(read_fd)
        if write_fd is not None:
            os.close(write_fd)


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


def display_environment(display):
    environment = dict(os.environ, DISPLAY=display)
    environment.pop("WAYLAND_DISPLAY", None)
    return environment


def click(xdo, display, window_id, x, y):
    """Inject a real pointer click into the identified window on the private display."""
    environment = display_environment(display)
    subprocess.run([xdo, "mousemove", "--sync", "--window", window_id, str(x), str(y)],
                   env=environment, check=True, timeout=10)
    subprocess.run([xdo, "click", "--window", window_id, "1"],
                   env=environment, check=True, timeout=10)


def key(xdo, display, window_id, *keysyms):
    """Inject real key events into the identified window on the private display."""
    subprocess.run([xdo, "key", "--window", window_id, *keysyms],
                   env=display_environment(display), check=True, timeout=10)


def window_center(xdo, display, window_id):
    result = subprocess.run(
        [xdo, "getwindowgeometry", "--shell", window_id], env=display_environment(display),
        capture_output=True, text=True, timeout=10, check=True)
    geometry = dict(line.split("=", 1) for line in result.stdout.splitlines() if "=" in line)
    try:
        width, height = int(geometry["WIDTH"]), int(geometry["HEIGHT"])
    except (KeyError, ValueError) as error:
        raise ValueError(f"could not determine geometry of reader window {window_id}") from error
    if width < 1 or height < 1:
        raise ValueError(f"reader window {window_id} has invalid size {width}x{height}")
    return width // 2, height // 2


def grab(xwd_path, display, window_id, output, name):
    """Capture exactly one window into the evidence directory as an XWD file."""
    frame = output / f"{name}.xwd"
    subprocess.run([xwd_path, "-display", display, "-id", window_id, "-out", str(frame)],
                   check=True, timeout=30)
    if not frame.is_file():
        raise ValueError(f"frame capture produced no file: {frame}")
    if frame.stat().st_size == 0:
        raise ValueError(f"frame capture produced an empty file: {frame}")
    return frame


def run_case(output, tools, binary):
    """Drive one reader case end to end: private display, input, and window capture."""
    output.mkdir(parents=True, exist_ok=True)
    progress_log = output / "progress.log"
    xvfb_log = output / "xvfb.log"
    reader_log = output / "reader.log"
    server_environment = dict(os.environ)
    server_environment.pop("DISPLAY", None)
    xvfb = None
    app = None
    with progress_log.open("w") as stream:
        started = time.monotonic()

        def log(message):
            stream.write(f"[window elapsed={time.monotonic() - started:.2f}s] {message}\n")
            stream.flush()

        try:
            xvfb, display = start_xvfb(tools["Xvfb"], xvfb_log, server_environment)
            environment = display_environment(display)
            log(f"started isolated Xvfb display {display}")
            wait_until(lambda: display_ready(tools["xdotool"], display),
                       "isolated Xvfb display becomes ready", xvfb, log)
            with reader_log.open("w") as reader_stream:
                app = subprocess.Popen([str(binary)], cwd=ROOT, env=environment,
                                       start_new_session=True,
                                       stdout=reader_stream, stderr=subprocess.STDOUT)
            try:
                wait_until(lambda: window_exists(tools["xdotool"], display),
                           "skullfeed reader window appears", app, log)
            except ValueError as error:
                raise ValueError(
                    f"{error}; reader.log (last 20 lines):\n{log_tail(reader_log, 20)}") from error
            window_id = find_window(tools["xdotool"], display)
            log(f"ready: skullfeed reader window {window_id}")
            center_x, center_y = window_center(tools["xdotool"], display, window_id)
            click(tools["xdotool"], display, window_id, center_x, center_y)
            log(f"injected: center click into {window_id}")
            key(tools["xdotool"], display, window_id, "Right", "Escape")
            log(f"injected: Right Escape into {window_id}")
            grab(tools["xwd"], display, window_id, output, "after-input")
            log("captured: after-input.xwd")
        finally:
            for process in (app, xvfb):
                if process is not None:
                    stop_process(process)

    if app is not None and app.returncode not in (0, None):
        raise ValueError(
            f"skullfeed reader exited with {app.returncode} under Xvfb\n"
            f"reader.log (last 20 lines):\n{log_tail(reader_log, 20)}")


def display_ready(xdo, display):
    result = subprocess.run([xdo, "getdisplaygeometry"], env=display_environment(display),
                            capture_output=True, timeout=10, check=False)
    return result.returncode == 0


def window_exists(xdo, display):
    return bool(search_windows(xdo, display))


def find_window(xdo, display):
    windows = search_windows(xdo, display)
    if not windows:
        raise ValueError("no visible skullfeed reader window found")
    return windows[0]


def search_windows(xdo, display):
    result = subprocess.run(
        [xdo, "search", "--onlyvisible", "--name", "skullfeed"],
        env=display_environment(display), capture_output=True, text=True, timeout=10, check=False)
    if result.returncode != 0:
        return []
    return result.stdout.split()


def wait_until(predicate, label, process, log):
    """Wait for a predicate; a dead process fails immediately."""
    deadline = time.monotonic() + APPEARANCE_TIMEOUT
    log(f"wait: {label}")
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise ValueError(f"process exited with {process.returncode} waiting for {label}")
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
