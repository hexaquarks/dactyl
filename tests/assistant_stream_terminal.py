"""Verify the native Codex stream through the production event loop in detached tmux."""

import argparse
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import tempfile
import time

from pdf_terminal import (
    FOCUS_PDF,
    FRAME_END,
    KITTY_COMMAND,
    KITTY_PLACEHOLDER,
    KITTY_REPLY,
    LEAVE_SCREEN,
    PAPER_ID,
    PROBE,
    RIGHT,
    ROOT,
    TIMEOUT,
    build_fixture_runner,
    create_profile,
    run_in_pty,
    terminal_environment,
)


SCREEN_POLL_SECONDS = 0.05
TERMINAL_ROWS = 24
TITLE = "PDF terminal fixture"
SECOND_TITLE = "Second paper version"
QUESTION = "What did the detector see?"
PARTIAL = "The fixture reports ten photons"
CITATION = "[PDF p. 1]"
WAITING = "Waiting"
WRITING = "Writing"
CONTEXT = "Context from 2 pages"
NAVIGATION_QUESTION = "Can I browse while this is pending?"
BRAILLE_GLYPH = re.compile(r"[\u2801-\u28ff]")
MIN_SPINNER_UPDATES = 4


def add_second_version(profile, first_record):
    second_id = PAPER_ID.removesuffix("v1") + "v2"
    record = json.loads(first_record.read_text())
    record["paper"]["id"]["version"] = 2
    record["paper"]["title"] = SECOND_TITLE
    first_record.with_name(f"{second_id}.json").write_text(json.dumps(record))
    shutil.copyfile(profile / "pdf" / f"{PAPER_ID}.pdf", profile / "pdf" / f"{second_id}.pdf")


def codex_fixture(directory):
    executable = directory / "codex"
    executable.write_text(
        "#!/bin/sh\n"
        'if [ "$*" = "login status" ]; then\n'
        "    printf '%s\\n' 'Logged in using ChatGPT' >&2\n"
        "    exit 0\n"
        "fi\n"
        f"exec python3 {shlex.quote(str(directory / 'codex_app_server.py'))}\n"
    )
    executable.chmod(0o700)
    shutil.copyfile(ROOT / "tests/fixtures/assistant/codex_app_server.py", directory / "codex_app_server.py")


def fixture_environment(directory, terminal):
    environment = terminal_environment(terminal)
    for name in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "CODEX_API_KEY"):
        environment.pop(name, None)
    for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
        environment[name] = "http://127.0.0.1:9"
    environment.pop("NO_PROXY", None)
    environment.pop("no_proxy", None)
    environment["CODEX_HOME"] = str(directory / "codex-home")
    environment["PATH"] = os.pathsep.join([str(directory), environment["PATH"]])
    return environment


def stream_in_terminal(binary, directory, capture_directory):
    profile = directory / "profile"
    first_record = create_profile(profile)
    add_second_version(profile, first_record)
    codex_fixture(directory)
    gate = directory / "gate"
    release = directory / "release"
    invalid_page = directory / "invalid-page"
    socket = directory / "terminal.sock"
    environment = fixture_environment(directory, "xterm-256color")

    def tmux(*arguments, check=True):
        return subprocess.run(
            ["tmux", "-S", socket, "-f", "/dev/null", *arguments],
            env=environment,
            text=True,
            capture_output=True,
            check=check,
        ).stdout

    def press(*keys):
        tmux("send-keys", "-t", "stream", *keys)

    def type_text(text):
        tmux("send-keys", "-t", "stream", "-l", text)

    def expect(*visible, absent=()):
        deadline = time.monotonic() + TIMEOUT
        while time.monotonic() < deadline:
            screen = tmux("capture-pane", "-pt", "stream")
            if all(text in screen for text in visible) and all(text not in screen for text in absent):
                return screen

            time.sleep(SCREEN_POLL_SECONDS)

        raise AssertionError(f"Expected {visible!r}, excluding {absent!r}. Screen:\n{screen}")

    def capture(name):
        if capture_directory is not None:
            frame = tmux("capture-pane", "-ept", "stream")
            (capture_directory / f"{name}.ansi").write_text(frame)

    def wait_for_thinking_frame_after(delta_file, previous_screen):
        def marker(screen):
            line = next(line for line in screen.splitlines() if WAITING in line)
            return line.split(WAITING)[0]

        previous_marker = marker(previous_screen)
        deadline = time.monotonic() + TIMEOUT
        while time.monotonic() < deadline:
            screen = expect(WAITING, absent=(PARTIAL, CITATION))
            if delta_file.exists() and marker(screen) != previous_marker:
                return screen

            time.sleep(SCREEN_POLL_SECONDS)

        raise AssertionError(f"Spinner stopped after fixture delta {delta_file.name}")

    try:
        launch = shlex.join([str(binary), str(profile)])
        tmux("new-session", "-d", "-s", "stream", "-x", "132", "-y", str(TERMINAL_ROWS), launch)
        expect(TITLE, SECOND_TITLE)
        press("C-x", "p", "Enter")
        expect("Page 1 / 2", "GPT-6.3 Astra")
        press("C-j")
        type_text("/model")
        press("Enter", "Down")
        expect("GPT-6.3 Astra (current)", "› GPT-6.2 Sol")
        press("Escape")
        expect("GPT-6.3 Astra", absent=("Choose a model",))

        type_text("/model")
        press("Enter", "Down", "Enter")
        expect("GPT-6.2 Sol", absent=("Choose a model",))
        preferences = profile / "library" / "assistant" / "provider.json"
        assert json.loads(preferences.read_text())["model"] == "gpt-6.2-sol"

        type_text(QUESTION)
        expect(f"› {QUESTION}")
        capture("question")

        gate.touch()
        (directory / "first-text-gate").touch()
        submitted = time.monotonic()
        press("Enter")
        first = expect(WAITING, CONTEXT, "Cancel", QUESTION, absent=(PARTIAL, CITATION))
        first_visible_ms = (time.monotonic() - submitted) * 1000
        capture("thinking")

        after_structure = wait_for_thinking_frame_after(directory / "structural-delta", first)
        thread = json.loads((directory / "thread").read_text())
        assert thread["model"] == "gpt-6.2-sol"
        capture("thinking-next")

        (directory / "heading-release").touch()
        wait_for_thinking_frame_after(directory / "heading-delta", after_structure)
        navigation_started = time.monotonic()
        press("C-x", "p", "PageDown")
        expect("Page 2 / 2", WAITING, absent=(PARTIAL,))
        navigation_ms = (time.monotonic() - navigation_started) * 1000
        print(f"Detached tmux submit to Waiting: {first_visible_ms:.0f} ms; pending page turn: {navigation_ms:.0f} ms")
        press("PageUp")
        expect("Page 1 / 2", WAITING)
        press("C-j", "Escape")
        expect("Request cancelled.", f"› {QUESTION}", absent=(WAITING, PARTIAL))
        capture("thinking-cancelled")

        press("Enter")
        expect(WAITING, absent=("Request cancelled.", PARTIAL))
        (directory / "first-text-release").touch()
        expect(PARTIAL, WRITING, CONTEXT, "Cancel", absent=(WAITING, CITATION))
        assert not release.exists()
        capture("streaming")

        press("Escape")
        expect("Request cancelled.", f"› {QUESTION}", absent=(PARTIAL, WAITING, WRITING, CITATION))
        release.touch()
        capture("cancelled")

        (directory / "rejected-session").touch()
        (directory / "rejection-gate").touch()
        press("Enter")
        expect(WAITING, absent=(PARTIAL,))
        (directory / "reject-release").touch()
        expect("Codex sign-in rejected.", f"› {QUESTION}", absent=(WAITING, PARTIAL))
        capture("thinking-failed")
        (directory / "rejected-session").unlink()
        (directory / "rejection-gate").unlink()

        invalid_page.touch()
        press("Enter")
        expect("invalid reply or", "page reference.", f"› {QUESTION}", absent=(PARTIAL, WAITING, WRITING, CITATION))
        invalid_page.unlink()
        release.unlink()
        (directory / "first-text-release").unlink()

        press("Enter")
        expect(WAITING, absent=(PARTIAL,))
        (directory / "first-text-release").touch()
        expect(PARTIAL, WRITING, CONTEXT, "Cancel", absent=(WAITING, CITATION))
        release.touch()
        expect(f"{PARTIAL}.", CITATION, absent=(WAITING, WRITING, CONTEXT))
        capture("finalized")

        for question in (
            "What was the method?",
            "When did they measure it?",
            "What could affect the result?",
            "Was there a control?",
        ):
            type_text(question)
            press("Enter")
            expect(f"> {question}", CITATION, absent=(WAITING, WRITING, CONTEXT))

        release.unlink()
        type_text(NAVIGATION_QUESTION)
        press("Enter")
        expect(NAVIGATION_QUESTION, PARTIAL, WRITING, absent=(f"> {QUESTION}",))
        # Two viewport heights reach the first turn even with blank lines between turns.
        press(*(["Up"] * (2 * TERMINAL_ROWS)))
        expect(f"> {QUESTION}", WRITING, absent=(NAVIGATION_QUESTION,))
        capture("pending-history")

        press("C-x", "p", "PageDown")
        expect("Page 2 / 2", WRITING)
        press("C-j", "Escape")
        expect("Request cancelled.", f"› {NAVIGATION_QUESTION}", absent=(WRITING,))
        capture("navigation-cancelled")

        press("C-x", "p", "PageUp")
        expect("Page 1 / 2")

        press("C-j", "Enter")
        expect(NAVIGATION_QUESTION, PARTIAL, WRITING)
        press("C-x", "p", "Escape")
        expect(TITLE, SECOND_TITLE, absent=(PARTIAL, WRITING, CITATION))
        press("Down", "Enter")
        expect("Page 1 / 2", SECOND_TITLE, absent=(PARTIAL, WRITING, CITATION, NAVIGATION_QUESTION))
        release.touch()
        capture("switched")
    finally:
        tmux("kill-server", check=False)


def thinking_keeps_the_pdf_pixels_steady(binary, directory, capture_directory):
    directory.mkdir()
    profile = directory / "profile"
    create_profile(profile)
    codex_fixture(directory)
    (directory / "first-text-gate").touch()
    environment = fixture_environment(directory, "xterm-kitty")

    def has_animation_frames(data):
        glyphs = BRAILLE_GLYPH.findall(data.decode(errors="replace"))
        return data.endswith(FRAME_END) and len(glyphs) >= MIN_SPINNER_UPDATES

    with run_in_pty([binary, profile], environment, rows=24, columns=132) as (terminal, process):
        terminal.wait(PROBE)
        terminal.send(KITTY_REPLY)
        terminal.wait(TITLE.encode())
        terminal.send(FOCUS_PDF + b"\r")
        terminal.image()

        terminal.send(b"\x0a" + QUESTION.encode() + b"\r")
        terminal.wait(WAITING.encode())

        # Observe several synchronized frames while the first readable text remains gated.
        updates = terminal.wait(has_animation_frames)
        glyphs = BRAILLE_GLYPH.findall(updates.decode())
        assert len(set(glyphs)) >= MIN_SPINNER_UPDATES
        assert (directory / "structural-delta").exists()
        assert KITTY_COMMAND.search(updates) is None
        assert KITTY_PLACEHOLDER not in updates

        if capture_directory is not None:
            (capture_directory / "thinking-kitty-wire.bin").write_bytes(updates)

        print(f"Kitty PTY: {len(glyphs)} spinner updates, {len(updates)} bytes, no PDF updates")

        terminal.send(b"\x1b")
        # The terminal can move the cursor across the space between the two words.
        cancellation = terminal.wait(b"cancelled.")
        assert b"Request" in cancellation

        terminal.send(FOCUS_PDF + b"q")
        terminal.wait(b"Quit & discard")
        terminal.send(RIGHT + b"\r")
        terminal.wait(LEAVE_SCREEN)
        assert process.wait(timeout=TIMEOUT) == 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--capture-dir", type=Path)
    args = parser.parse_args()
    if args.capture_dir is not None:
        args.capture_dir.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="didakt-stream-", dir="/tmp") as temporary:
        directory = Path(temporary)
        binary = build_fixture_runner(directory)
        stream_in_terminal(binary, directory, args.capture_dir)
        thinking_keeps_the_pdf_pixels_steady(binary, directory / "kitty", args.capture_dir)

    print("Detached tmux verified Codex streaming, transcript navigation, focus, cancel, citations, and paper isolation.")
