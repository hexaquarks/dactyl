"""Verify the native Codex stream through the production event loop in detached tmux."""

import argparse
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import time

from pdf_terminal import PAPER_ID, ROOT, TIMEOUT, build_fixture_runner, create_profile, terminal_environment


SCREEN_POLL_SECONDS = 0.05
TERMINAL_ROWS = 24
TITLE = "PDF terminal fixture"
SECOND_TITLE = "Second paper version"
QUESTION = "What did the detector see?"
PARTIAL = "The fixture reports ten photons"
CITATION = "[PDF p. 1]"
WAITING = "Waiting for reply"
NAVIGATION_QUESTION = "Can I browse while this is pending?"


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


def stream_in_terminal(binary, directory, capture_directory):
    profile = directory / "profile"
    first_record = create_profile(profile)
    add_second_version(profile, first_record)
    codex_fixture(directory)
    gate = directory / "gate"
    release = directory / "release"
    invalid_page = directory / "invalid-page"
    socket = directory / "terminal.sock"

    environment = terminal_environment("xterm-256color")
    for name in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "CODEX_API_KEY"):
        environment.pop(name, None)
    for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
        environment[name] = "http://127.0.0.1:9"
    environment.pop("NO_PROXY", None)
    environment.pop("no_proxy", None)
    environment["CODEX_HOME"] = str(directory / "codex-home")
    environment["PATH"] = os.pathsep.join([str(directory), environment["PATH"]])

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
                return

            time.sleep(SCREEN_POLL_SECONDS)

        raise AssertionError(f"Expected {visible!r}, excluding {absent!r}. Screen:\n{screen}")

    def capture(name):
        if capture_directory is not None:
            frame = tmux("capture-pane", "-ept", "stream")
            (capture_directory / f"{name}.ansi").write_text(frame)

    try:
        launch = shlex.join([str(binary), str(profile)])
        tmux("new-session", "-d", "-s", "stream", "-x", "132", "-y", str(TERMINAL_ROWS), launch)
        expect(TITLE, SECOND_TITLE)
        press("C-x", "p", "Enter")
        expect("Page 1 / 2", "GPT-6.2 Sol")
        press("C-j")
        type_text(QUESTION)
        expect(f"› {QUESTION}")
        capture("question")

        gate.touch()
        press("Enter")
        expect(PARTIAL, WAITING, absent=(CITATION,))
        assert not release.exists()
        capture("streaming")

        press("Escape")
        expect("Request cancelled.", f"› {QUESTION}", absent=(PARTIAL, WAITING, CITATION))
        release.touch()
        capture("cancelled")

        invalid_page.touch()
        press("Enter")
        expect("invalid reply or", "page reference.", f"› {QUESTION}", absent=(PARTIAL, WAITING, CITATION))
        invalid_page.unlink()
        release.unlink()

        press("Enter")
        expect(PARTIAL, WAITING, absent=(CITATION,))
        release.touch()
        expect(f"{PARTIAL}.", CITATION, absent=(WAITING,))
        capture("finalized")

        for question in (
            "What was the method?",
            "When did they measure it?",
            "What could affect the result?",
            "Was there a control?",
        ):
            type_text(question)
            press("Enter")
            expect(f"> {question}", CITATION, absent=(WAITING,))

        release.unlink()
        type_text(NAVIGATION_QUESTION)
        press("Enter")
        expect(NAVIGATION_QUESTION, WAITING, absent=(f"> {QUESTION}",))
        # Two viewport heights reach the first turn even with blank lines between turns.
        press(*(["Up"] * (2 * TERMINAL_ROWS)))
        expect(f"> {QUESTION}", WAITING, absent=(NAVIGATION_QUESTION,))
        capture("pending-history")

        press("C-x", "p", "PageDown")
        expect("Page 2 / 2", WAITING)
        press("C-j", "Escape")
        expect("Request cancelled.", f"› {NAVIGATION_QUESTION}", absent=(WAITING,))
        capture("navigation-cancelled")

        press("C-x", "p", "PageUp")
        expect("Page 1 / 2")

        press("C-j", "Enter")
        expect(NAVIGATION_QUESTION, WAITING)
        press("C-x", "p", "Escape")
        expect(TITLE, SECOND_TITLE, absent=(PARTIAL, WAITING, CITATION))
        press("Down", "Enter")
        expect("Page 1 / 2", SECOND_TITLE, absent=(PARTIAL, WAITING, CITATION, NAVIGATION_QUESTION))
        release.touch()
        capture("switched")
    finally:
        tmux("kill-server", check=False)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--capture-dir", type=Path)
    args = parser.parse_args()
    if args.capture_dir is not None:
        args.capture_dir.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="dactyl-stream-", dir="/tmp") as temporary:
        directory = Path(temporary)
        stream_in_terminal(build_fixture_runner(directory), directory, args.capture_dir)

    print("Detached tmux verified Codex streaming, transcript navigation, focus, cancel, citations, and paper isolation.")
