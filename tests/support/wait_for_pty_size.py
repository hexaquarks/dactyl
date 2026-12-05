"""Wait for Ghostty's PTY to receive its final geometry before starting BSD script."""

import os
from pathlib import Path
import sys
import termios
import time

POLL_INTERVAL_SECONDS = 0.01


def wait_for_size(expected_file, timeout_seconds):
    terminal = sys.stdin.fileno()
    expected = None
    actual = termios.tcgetwinsize(terminal)
    deadline = time.monotonic() + timeout_seconds
    while time.monotonic() < deadline:
        if expected is None:
            try:
                expected = tuple(map(int, expected_file.read_text().split()))
            except FileNotFoundError:
                pass

        if actual == expected:
            return

        time.sleep(POLL_INTERVAL_SECONDS)
        actual = termios.tcgetwinsize(terminal)

    raise SystemExit(f"Ghostty PTY size did not settle (rows, columns): expected {expected}, got {actual}.")


if __name__ == "__main__":
    _, expected_path, timeout, *command = sys.argv
    wait_for_size(Path(expected_path), float(timeout))
    os.execv(command[0], command)
