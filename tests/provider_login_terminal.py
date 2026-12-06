"""Exercise slash completion through Dactyl's event loop in a detached terminal."""

from pathlib import Path
import json
import os
import shlex
import subprocess
import tempfile
import time
from uuid import UUID

from pdf_terminal import TIMEOUT, build_fixture_runner, create_profile, terminal_environment

SCREEN_POLL_SECONDS = 0.05
SELECTED_LOGIN = "› /login"
SELECTED_LOGOUT = "› /logout"
CODEX_STATUS = "Logged in using ChatGPT"


def fake_codex(directory, codex_home):
    executable = directory / "codex"
    browser_log = codex_home / "codex-browser-login"
    (codex_home / "existing-login").touch()
    executable.write_text(
        "#!/bin/sh\n"
        f"test \"$CODEX_HOME\" = {shlex.quote(str(codex_home))} || exit 1\n"
        "if [ \"$*\" = 'login status' ]; then\n"
        "    test -f \"$CODEX_HOME/existing-login\" || exit 1\n"
        f"    printf '%s\\n' '{CODEX_STATUS}' >&2\n"
        "    exit 0\n"
        "fi\n"
        "if [ \"$*\" = 'login' ]; then\n"
        f"    printf '%s\\n' 'fixture-browser-login' > {shlex.quote(str(browser_log))}\n"
        "    exit 0\n"
        "fi\n"
        "exit 1\n"
    )
    executable.chmod(0o700)
    return browser_log


def test_slash_login(binary, directory):
    profile = directory / "profile"
    create_profile(profile)
    socket = directory / "terminal.sock"
    environment = terminal_environment("xterm-256color")
    home = directory / "home"
    codex_home = home / ".codex"
    codex_home.mkdir(parents=True)
    environment.update(HOME=str(home), CODEX_HOME=str(codex_home))
    for name in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "CODEX_API_KEY"):
        environment.pop(name, None)
    for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
        environment[name] = "http://127.0.0.1:9"
    environment.pop("NO_PROXY", None)
    environment.pop("no_proxy", None)
    browser_log = fake_codex(directory, codex_home)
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
        tmux("send-keys", "-t", "paper-chat", *keys)

    def type_text(text):
        tmux("send-keys", "-t", "paper-chat", "-l", text)

    def click_label(screen, label):
        for row, line in enumerate(screen.splitlines(), start=1):
            if label in line:
                column = line.index(label) + 1
                for event in ("M", "m"):
                    data = f"\x1b[<0;{column};{row}{event}".encode()
                    tmux("send-keys", "-Ht", "paper-chat", *data.hex(" ").split())
                return

        raise AssertionError(f"No {label!r} to click in:\n{screen}")

    def expect_screen(*visible, absent=()):
        deadline = time.monotonic() + TIMEOUT
        while time.monotonic() < deadline:
            screen = tmux("capture-pane", "-pt", "paper-chat")
            if all(text in screen for text in visible) and all(text not in screen for text in absent):
                return screen
            time.sleep(SCREEN_POLL_SECONDS)

        raise AssertionError(f"Expected {visible!r}, excluding {absent!r}. Screen:\n{screen}")

    try:
        launch = shlex.join([str(binary), str(profile)])
        tmux("new-session", "-d", "-s", "paper-chat", "-x", "120", "-y", "24", launch)
        expect_screen("PDF terminal fixture", absent=("AI Chat",))
        press("C-x", "p", "Enter")
        expect_screen("Page 1 / 2", "AI Chat  |  Notes", "Ctrl-x m  Notes")
        press("C-j")
        type_text("/")
        expect_screen(SELECTED_LOGIN, "/logout", "/model")

        type_text("log")
        expect_screen(SELECTED_LOGIN, "/logout", absent=("/model",))
        press("Down")
        expect_screen(SELECTED_LOGOUT, "/login", absent=("/model",))
        press("Up")
        expect_screen(SELECTED_LOGIN)

        press("Escape")
        expect_screen("› /log", absent=("/login", "/logout"))
        press("BSpace")
        type_text("g")
        expect_screen(SELECTED_LOGIN, "/logout")
        press("Enter")
        expect_screen("Choose a provider", "OpenAI / ChatGPT", "Anthropic / Claude")
        press("Escape")
        expect_screen("Ctrl-x m  Notes", absent=("Choose a provider", "/logout"))

        type_text("/login")
        press("Enter", "Enter")
        expect_screen("Use the existing Codex login")
        press("Down", "Down", "Down", "Down", "Enter")
        expect_screen("Connected to ChatGPT / Codex with gpt-6.2-sol")
        preferences_path = profile / "library" / "assistant" / "provider.json"
        preferences = json.loads(preferences_path.read_text())
        initial_revision = preferences.pop("credential_revision")
        assert UUID(initial_revision).version == 4
        assert preferences == {
            "provider": "codex",
            "model": "gpt-6.2-sol",
            "key_source": "saved",
        }
        press("Enter")

        type_text("/model")
        press("Enter")
        expect_screen("Choose a model", "› gpt-6.2-sol", "gpt-6.1-sol")
        press("Down", "Enter")
        expect_screen("Ctrl-x m  Notes", absent=("Choose a model", "Provider settings"))
        preferences = json.loads(preferences_path.read_text())
        assert preferences["model"] == "gpt-6.1-sol"
        assert preferences["credential_revision"] == initial_revision

        type_text("/login")
        press("Enter", "Enter", "Down", "Enter")
        expect_screen("Enter an API key")
        tmux("set-buffer", "bad-fixture-key\nwith-a-second-line")
        tmux("paste-buffer", "-pt", "paper-chat")
        expect_screen("Enter an API key", "without spaces or line breaks", absent=("bad-fixture-key",))
        tmux("set-buffer", "next-fixture-key\n")
        tmux("paste-buffer", "-pt", "paper-chat")
        expect_screen("Enter an API key", "****************", absent=("next-fixture-key", "Loading available models"))
        press("Escape")

        type_text("/login")
        press("Enter", "Enter", "Enter")
        expect_screen("Connected to ChatGPT / Codex with gpt-6.2-sol")
        assert browser_log.read_text() == "fixture-browser-login\n"
        browser_revision = json.loads(preferences_path.read_text())["credential_revision"]
        assert UUID(browser_revision).version == 4 and browser_revision != initial_revision
        tmux("resize-window", "-t", "paper-chat", "-x", "40", "-y", "16")
        success = expect_screen("Connected to ChatGPT / Codex with", "gpt-6.2-sol.", "Close")
        click_label(success, "Close")
        expect_screen("Ctrl-x m  Notes", absent=("Connected to",))
        tmux("resize-window", "-t", "paper-chat", "-x", "120", "-y", "24")
        expect_screen("Page 1 / 2", "GPT-6.2 Sol")

        press("C-j")
        type_text("/model")
        press("Enter")
        expect_screen("Choose a model", "› gpt-6.2-sol", "gpt-6.1-sol")
        press("Down", "Enter", "/")
        expect_screen("gpt-6.1-sol", SELECTED_LOGIN, absent=("Provider settings",))
        type_text("log")
        expect_screen(SELECTED_LOGIN, "/logout", absent=("/model",))
        press("Enter")
        expect_screen("Choose a provider", "OpenAI / ChatGPT", "Anthropic / Claude")
        press("Escape")
        expect_screen("gpt-6.1-sol", absent=("Choose a provider",))
    finally:
        tmux("kill-server", check=False)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="dactyl-login-", dir="/tmp") as temporary:
        directory = Path(temporary)
        test_slash_login(build_fixture_runner(directory), directory)
    print("Detached tmux verified Codex sign-in, keyboard and compact mouse dismissal, model selection, and masked paste.")
