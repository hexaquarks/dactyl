import os
from pathlib import Path
import pty
import select
import signal
import subprocess
import termios
import time

BINARY = Path(__file__).resolve().parents[1] / "target" / "debug" / "dactyl"
TIMEOUT_SECONDS = 3
IDLE_BEFORE_SIGTERM_SECONDS = 0.1
READ_SIZE = 65536
LOCAL_FLAGS_INDEX = 3
ENTER_ALTERNATE_SCREEN = b"\x1b[?1049h"
LEAVE_ALTERNATE_SCREEN = b"\x1b[?1049l"
# Crossterm enables SGR mouse reports and must disable them at teardown.
ENABLE_SGR_MOUSE = b"\x1b[?1006h"
DISABLE_SGR_MOUSE = b"\x1b[?1006l"


def read_until(terminal, marker):
    deadline = time.monotonic() + TIMEOUT_SECONDS
    output = bytearray()

    while marker not in output:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break

        ready, _, _ = select.select([terminal], [], [], remaining)
        if not ready:
            break

        output.extend(os.read(terminal, READ_SIZE))

    return output


def terminal_settings(terminal):
    settings = termios.tcgetattr(terminal)

    # macOS sets PENDIN when switching back to canonical mode.
    settings[LOCAL_FLAGS_INDEX] &= ~getattr(termios, "PENDIN", 0)

    return settings


def test_sigterm_restores_terminal(binary=BINARY):
    master, slave = pty.openpty()
    try:
        termios.tcsetwinsize(slave, (12, 96))
        original_settings = terminal_settings(slave)

        # Test a text terminal that never replies to the graphics probe.
        environment = os.environ.copy()
        for variable in ("HERDR_PANE_ID", "NO_COLOR", "TMUX", "TMUX_PANE"):
            environment.pop(variable, None)
        environment.update(TERM="xterm-256color", TERM_PROGRAM="dactyl-test")

        with subprocess.Popen([binary], stdin=slave, stdout=slave, stderr=slave, env=environment) as child:
            try:
                output = read_until(master, b"Saved papers")
                assert b"Saved papers" in output, "Dactyl did not draw its initial workspace"
                assert ENTER_ALTERNATE_SCREEN in output
                assert ENABLE_SGR_MOUSE in output
                assert terminal_settings(slave) != original_settings, "Dactyl did not enter raw mode"

                # Deliver the signal while Dactyl is waiting for input.
                time.sleep(IDLE_BEFORE_SIGTERM_SECONDS)
                child.send_signal(signal.SIGTERM)
                output = read_until(master, LEAVE_ALTERNATE_SCREEN)
                status = child.wait(timeout=TIMEOUT_SECONDS)

                assert DISABLE_SGR_MOUSE in output
                restored = terminal_settings(slave) == original_settings
                left_alternate_screen = LEAVE_ALTERNATE_SCREEN in output
                assert (status, restored, left_alternate_screen) == (0, True, True), (
                    f"SIGTERM exit status {status}, terminal restored {restored}, "
                    f"left alternate screen {left_alternate_screen}"
                )
            finally:
                if child.poll() is None:
                    child.kill()
    finally:
        os.close(master)
        os.close(slave)


if __name__ == "__main__":
    test_sigterm_restores_terminal()
    print("SIGTERM restored the PTY and left the alternate screen")
