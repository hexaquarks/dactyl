"""Verify multiline chat paste against a mock App Server in detached tmux."""

import argparse
import json
import os
from pathlib import Path
import shlex
import signal
import subprocess
import tempfile
import time

from assistant_stream_terminal import CITATION, SCREEN_POLL_SECONDS, codex_fixture
from pdf_terminal import PAPER_ID, TIMEOUT, build_fixture_runner, create_profile, terminal_environment


WIDTH = 132
HEIGHT = 24
DRAFT_PREFIX = "Compare café: "
DRAFT_SUFFIX = " in the study."
CARET_CHARACTER = "ø"
PASTED_TEXT = "α peaks\nβ fades"
CARET_EDIT = " slowly"
EXIT_MARKER = "Fixture app exited"
BUFFERED_KEY = "buffered-fixture-key"


def exercise(binary, directory, capture_directory):
    profile = directory / "profile"
    create_profile(profile)
    codex_fixture(directory)
    socket = directory / "terminal.sock"
    app_pid = directory / "dactyl.pid"
    prompt = directory / "prompt"
    transcript = profile / "library" / "conversations" / f"{PAPER_ID}.json"

    environment = terminal_environment("xterm-256color")
    for name in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "CODEX_API_KEY"):
        environment.pop(name, None)
    for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
        environment[name] = "http://127.0.0.1:9"
    environment.pop("NO_PROXY", None)
    environment.pop("no_proxy", None)
    environment["HOME"] = str(directory)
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
        tmux("send-keys", "-t", "paste", *keys)

    def type_text(text):
        tmux("send-keys", "-t", "paste", "-l", text)

    def send_input_bytes(data):
        tmux("send-keys", "-Ht", "paste", *data.hex(" ").split())

    def expect(*visible, absent=(), before_enter=False):
        deadline = time.monotonic() + TIMEOUT
        while time.monotonic() < deadline:
            screen = tmux("capture-pane", "-pt", "paste")
            if before_enter:
                assert not prompt.exists(), "Clipboard paste submitted before explicit Enter"
            if all(text in screen for text in visible) and all(text not in screen for text in absent):
                return

            time.sleep(SCREEN_POLL_SECONDS)

        raise AssertionError(f"Expected {visible!r}. Screen:\n{screen}")

    def bracketed_paste_enabled():
        return tmux("display-message", "-pt", "paste", "#{bracket_paste_flag}").strip() == "1"

    def capture(name):
        if capture_directory is not None:
            frame = tmux("capture-pane", "-eNpt", "paste")
            (capture_directory / f"{name}.ansi").write_text(frame)

    try:
        app = shlex.join([str(binary), str(profile)])
        record_pid = f'echo "$$" > {shlex.quote(str(app_pid))}'
        runner = shlex.join(["sh", "-c", f"{record_pid} && exec {app}"])
        launch = f"{runner} && printf '%s\\n' {shlex.quote(EXIT_MARKER)} && exec cat"
        tmux("new-session", "-d", "-s", "paste", "-x", str(WIDTH), "-y", str(HEIGHT), launch)
        expect("PDF terminal fixture")
        assert not bracketed_paste_enabled()
        press("C-x", "p", "Enter")
        expect("Page 1 / 2")
        press("C-j")
        press("Left")
        expect("Novice")
        type_text("/login")
        press("Enter", "Enter", "Down", "Enter")
        expect("Enter an API key")
        assert bracketed_paste_enabled()

        # Queue Ctrl+C and split the old field's paste over two writes before typing the draft.
        queued_draft = "Compare "
        key_prefix, key_suffix = BUFFERED_KEY.split("-", maxsplit=1)
        send_input_bytes(f"\x03\x1b[200~{key_prefix}".encode("ascii"))
        send_input_bytes(f"-{key_suffix}\x1b[201~{queued_draft}".encode("ascii"))
        type_text(DRAFT_PREFIX.removeprefix(queued_draft) + DRAFT_SUFFIX)
        expect(f"› {DRAFT_PREFIX}{DRAFT_SUFFIX}", absent=(BUFFERED_KEY,), before_enter=True)
        press(*["Left"] * len(DRAFT_SUFFIX))
        capture("before-level-change")

        press("C-x", "Right")
        expect("Intermediate", DRAFT_PREFIX + DRAFT_SUFFIX, before_enter=True)
        capture("after-level-change")
        type_text(CARET_CHARACTER)
        edited_prefix = DRAFT_PREFIX + CARET_CHARACTER
        expect("Intermediate", edited_prefix + DRAFT_SUFFIX, before_enter=True)
        capture("after-unicode-input")

        tmux("set-buffer", PASTED_TEXT)
        tmux("paste-buffer", "-pt", "paste")
        first_line, last_line = PASTED_TEXT.splitlines()
        expect(edited_prefix + first_line, last_line + DRAFT_SUFFIX, before_enter=True)
        assert bracketed_paste_enabled()

        type_text(CARET_EDIT)
        last_line += CARET_EDIT + DRAFT_SUFFIX
        expect(edited_prefix + first_line, last_line, before_enter=True)
        capture("before-enter")

        press("C-x", "?")
        expect("Keybindings", before_enter=True)
        assert not bracketed_paste_enabled()
        press("Escape")
        expect(edited_prefix + first_line, last_line, before_enter=True)
        assert bracketed_paste_enabled()

        assert not (directory / "thread").exists()
        press("Enter")
        expect(CITATION)
        question = json.loads(prompt.read_text())["question"]
        assert question == edited_prefix + first_line + "\n" + last_line, repr(question)
        capture("after-enter")

        deadline = time.monotonic() + TIMEOUT
        while not transcript.exists() and time.monotonic() < deadline:
            time.sleep(SCREEN_POLL_SECONDS)

        assert transcript.exists(), "The saved paper did not checkpoint its multiline question"
        saved_turn, = json.loads(transcript.read_text())["turns"]
        assert saved_turn["question"] == question

        assert bracketed_paste_enabled()
        os.kill(int(app_pid.read_text()), signal.SIGTERM)
        expect(EXIT_MARKER)
        assert not bracketed_paste_enabled()
    finally:
        tmux("kill-server", check=False)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--capture-dir", type=Path)
    args = parser.parse_args()
    if args.capture_dir is not None:
        args.capture_dir.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="dactyl-paste-", dir="/tmp") as temporary:
        directory = Path(temporary)
        exercise(build_fixture_runner(directory), directory, args.capture_dir)

    print("Detached PTY verified Ctrl+X then Right changed the level and preserved the Unicode draft and caret.")
    print("Both pasted Unicode lines remained editable, with no request before explicit Enter.")
    print("The mock App Server and saved transcript both contain the exact question.")
    print("A buffered fixture key was discarded when its masked dialog closed.")
    print("Bracketed paste cleared under Help and on exit.")
