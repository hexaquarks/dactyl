"""Exercise Markdown notes and shutdown in a detached PTY with an offline profile."""

from contextlib import contextmanager
import fcntl
from pathlib import Path
import signal
import tempfile

from pdf_terminal import (
    FOCUS_PDF,
    FRAME_END,
    LEAVE_SCREEN,
    PAPER_ID,
    PROBE,
    STATUS_REPLY,
    TIMEOUT,
    build_fixture_runner,
    create_profile,
    run_in_pty,
    terminal_environment,
)

TOGGLE_NOTES = b"\x18m"
QUIT = b"\x18q"
SAVE = b"\x13"
HELP = b"\x18?"


@contextmanager
def open_notes(binary, profile, expected=b"Markdown notes"):
    environment = terminal_environment("xterm-256color")
    with run_in_pty([binary, profile], environment, rows=26, columns=120) as (terminal, process):
        terminal.wait(PROBE)
        terminal.send(STATUS_REPLY)
        terminal.wait(b"PDF terminal fixture")
        terminal.send(FOCUS_PDF + b"\r")
        # Wait for a pixel from the text-terminal raster. The page label can span ANSI updates.
        terminal.wait("▀".encode())
        terminal.send(TOGGLE_NOTES)
        terminal.wait(expected)

        yield terminal, process


def test_quit_and_restart(binary, profile):
    create_profile(profile)
    sidecar = profile / "pdf" / f"{PAPER_ID}.notes.md"
    with open_notes(binary, profile) as (terminal, process):
        terminal.send(b"# Offline notes\r- restored-offline" + QUIT)
        terminal.wait(LEAVE_SCREEN)
        assert process.wait(timeout=TIMEOUT) == 0

    assert sidecar.read_text() == "# Offline notes\n- restored-offline"

    with open_notes(binary, profile, expected=b"restored-offline") as (terminal, process):
        terminal.send(QUIT)
        terminal.wait(LEAVE_SCREEN)
        assert process.wait(timeout=TIMEOUT) == 0


def test_sigterm_retries_after_a_failed_flush(binary, profile):
    create_profile(profile)
    sidecar = profile / "pdf" / f"{PAPER_ID}.notes.md"
    with open_notes(binary, profile) as (terminal, process):
        sidecar.mkdir()
        terminal.send(b"Draft through SIGTERM!")
        terminal.wait(lambda data: b"!" in data and FRAME_END in data[data.index(b"!"):])
        process.send_signal(signal.SIGTERM)
        output = terminal.wait(b"Could not save notes")
        assert LEAVE_SCREEN not in output
        assert process.poll() is None

        sidecar.rmdir()
        process.send_signal(signal.SIGTERM)
        terminal.wait(LEAVE_SCREEN)
        assert process.wait(timeout=TIMEOUT) == 0

    assert sidecar.read_text() == "Draft through SIGTERM!"


def test_held_notes_lock_keeps_help_responsive_and_allows_retry(binary, profile):
    create_profile(profile)
    cache = profile / "pdf"
    sidecar = cache / f"{PAPER_ID}.notes.md"
    draft = "Draft during lock contention"

    with open_notes(binary, profile) as (terminal, process):
        with (cache / ".notes.lock").open("wb") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            terminal.send(draft.encode() + SAVE + HELP)

            output = terminal.wait(
                lambda data: b"Keybindings" in data and FRAME_END in data[data.index(b"Keybindings"):]
            )
            assert b"Could not save notes: notes are locked by another process" in output
            assert not sidecar.exists()

        terminal.send(b"\r" + SAVE + HELP)
        terminal.wait(b"Keybindings")
        assert sidecar.read_text() == draft

        terminal.send(b"\r" + QUIT)
        terminal.wait(LEAVE_SCREEN)
        assert process.wait(timeout=TIMEOUT) == 0


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="dactyl-notes-pty-") as temporary:
        directory = Path(temporary)
        runner = build_fixture_runner(directory)
        for test in (
            test_quit_and_restart,
            test_sigterm_retries_after_a_failed_flush,
            test_held_notes_lock_keeps_help_responsive_and_allows_retry,
        ):
            test(runner, directory / test.__name__)
            print(f"{test.__name__} passed")
