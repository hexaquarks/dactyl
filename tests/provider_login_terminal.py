"""Exercise slash completion through Dactyl's event loop in a detached terminal."""

from pathlib import Path
import shlex
import subprocess
import tempfile
import time

from pdf_terminal import TIMEOUT, build_fixture_runner, create_profile, terminal_environment

SCREEN_POLL_SECONDS = 0.05
SELECTED_LOGIN = "› /login"
SELECTED_LOGOUT = "› /logout"


def test_slash_login(binary, directory):
    profile = directory / "profile"
    create_profile(profile)
    socket = directory / "terminal.sock"
    environment = terminal_environment("xterm-256color")
    for name in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "CODEX_API_KEY"):
        environment.pop(name, None)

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

    def expect_screen(*visible, absent=()):
        deadline = time.monotonic() + TIMEOUT
        while time.monotonic() < deadline:
            screen = tmux("capture-pane", "-pt", "paper-chat")
            if all(text in screen for text in visible) and all(text not in screen for text in absent):
                return
            time.sleep(SCREEN_POLL_SECONDS)

        raise AssertionError(f"Expected {visible!r}, excluding {absent!r}. Screen:\n{screen}")

    try:
        launch = shlex.join([str(binary), str(profile)])
        tmux("new-session", "-d", "-s", "paper-chat", "-x", "120", "-y", "24", launch)
        expect_screen("PDF terminal fixture")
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
        expect_screen("No paper open", absent=("Choose a provider", "/logout"))
    finally:
        tmux("kill-server", check=False)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="dactyl-login-", dir="/tmp") as temporary:
        directory = Path(temporary)
        test_slash_login(build_fixture_runner(directory), directory)
    print("Detached PTY verified slash suggestions, filtering, selection and dismissal")
