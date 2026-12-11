"""Verify navigation and text entry through the event loop in a detached tmux PTY."""

import argparse
import json
import shlex
import subprocess
import tempfile
import time
from pathlib import Path

from pdf_terminal import ROOT, TIMEOUT, build_fixture_runner, create_profile, terminal_environment

SESSION = "vim-navigation"
POLL_INTERVAL = 0.02
EDIT_TEXT = "jkhlnp"
ABSTRACT_SCROLL_STEPS = 60
LAYOUTS = {"wide": (120, 28), "compact": (58, 18)}


class Screen:
    def __init__(self, directory):
        self.command = ["tmux", "-S", directory / "terminal.sock", "-f", "/dev/null"]
        self.environment = terminal_environment("xterm-256color")
        for name in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "CODEX_API_KEY"):
            self.environment.pop(name, None)

    def tmux(self, *arguments, check=True):
        return subprocess.run(
            [*self.command, *arguments],
            env=self.environment,
            text=True,
            capture_output=True,
            timeout=TIMEOUT,
            check=check,
        ).stdout

    def press(self, *keys):
        self.tmux("send-keys", "-t", SESSION, *keys)

    def type_text(self, text):
        self.tmux("send-keys", "-lt", SESSION, text)

    def capture(self, color=False):
        options = ["-e"] if color else []
        return self.tmux("capture-pane", "-pt", SESSION, *options)

    def expect(self, *visible, absent=()):
        deadline = time.monotonic() + TIMEOUT
        while time.monotonic() < deadline:
            image = self.capture()
            if all(text in image for text in visible) and all(text not in image for text in absent):
                return image
            time.sleep(POLL_INTERVAL)

        raise AssertionError(f"Expected {visible!r}, excluding {absent!r}. Screen:\n{image}")


def exercise_workspace(screen, save):
    screen.expect("Saved papers", "Browse arXiv", "Following")
    screen.press("j", "j", "l")
    screen.expect("▼  Following", "Star subjects")
    screen.press("h")
    screen.expect("▶  Following", absent=("Star subjects",))
    screen.press("Home", "Enter")
    screen.expect("PDF terminal fixture")
    screen.press("f")
    screen.expect("Filter saved papers", "[x] All subjects")
    screen.press("j", "Space")
    screen.expect("[x] Astrophysics of Galaxies")
    screen.press("Enter")
    screen.expect("f  Astrophysics of Galaxies", "PDF terminal fixture")
    screen.press("Enter")
    screen.expect("Page 1 / 2", "▀")
    save("01-reader")

    screen.press("h", "k", "l", "l")
    screen.expect("Page 2 / 2", "▀")
    save("02-page-turn")
    screen.press("h")
    screen.expect("Page 1 / 2", "▀")

    screen.press("C-x", "m")
    screen.expect("Ctrl-x v", "Preview")
    screen.press("C-x", "m")


def exercise_selectors(screen, save):
    screen.type_text("/")
    screen.expect("› /login")
    save("03-slash-first")
    screen.press("C-p", "C-n")
    screen.expect("› /logout")
    save("04-slash-next")
    screen.press("C-p")
    screen.expect("› /login")
    save("04b-slash-previous")
    screen.press("C-n", "C-n", "C-n")
    screen.expect("› /model")
    screen.press("C-p", "Up", "Enter")
    screen.expect("Choose a provider", "› OpenAI / ChatGPT")
    screen.press("C-p", "C-n", "C-n")
    screen.expect("› Anthropic / Claude")
    save("05-provider")
    screen.press("Enter")
    screen.expect("Choose a sign-in method", "› Sign in with a new API key")
    screen.press("C-p", "C-n", "C-n", "C-n")
    screen.expect("› Use ANTHROPIC_API_KEY")
    save("06-method")
    screen.press("C-p", "Up", "Enter")
    screen.expect("Enter an API key")
    screen.type_text(EDIT_TEXT)
    screen.press("C-n", "C-p")
    screen.expect("› ******", absent=(EDIT_TEXT, "*******"))
    save("07-masked-field")
    screen.press("Escape")
    screen.expect(absent=("Enter an API key",))

    screen.type_text("/model")
    screen.press("Enter", "C-p")
    screen.expect("Choose a model", "› gpt-6.2-sol")
    screen.press("C-n")
    screen.expect("› gpt-6.1-sol")
    save("08-model")
    screen.press("Enter", EDIT_TEXT)
    screen.expect("gpt-6.1-sol", EDIT_TEXT, absent=("Provider settings", "Choose a model"))
    screen.press("C-n", "C-p")
    screen.expect(EDIT_TEXT, absent=("Choose a model", "/login"))
    save("09-chat-draft")


def exercise_discover_and_help(screen, save):
    screen.press("C-x", "n")
    screen.expect("+ Computer Science", absent=("› +",))
    screen.press("l")
    screen.expect("− Computer Science")
    screen.press("j")
    screen.expect("Artificial", "Intelligence", absent=("cs.AI",))
    screen.press("h", "h")
    screen.expect("+ Computer Science", absent=("› +", "cs.AI"))

    screen.press("f")
    screen.type_text(EDIT_TEXT)
    screen.expect(EDIT_TEXT)
    screen.press("Escape")
    screen.expect("+ Computer Science", absent=("› +",))
    screen.press("/")
    screen.type_text(EDIT_TEXT)
    screen.expect(EDIT_TEXT)
    screen.press("Enter")
    screen.expect("❯ Galaxies & their neighbors")
    screen.press("k", "j", "j")
    screen.expect("❯ Historical survey of galaxies")
    screen.press("a")
    screen.expect("An earlier study of galaxy populations.", absent=("Fixture conclusion.",))
    screen.press(*(["j"] * ABSTRACT_SCROLL_STEPS))
    screen.expect("Fixture conclusion.", absent=("An earlier study of galaxy populations.",))
    save("10-abstract")
    screen.press(*(["k"] * ABSTRACT_SCROLL_STEPS))
    screen.expect("An earlier study of galaxy populations.", absent=("Fixture conclusion.",))
    screen.press("Escape")
    screen.expect("❯ Historical survey of galaxies")
    screen.press("Escape")
    screen.expect(absent=("Historical survey of galaxies",))
    screen.press("C-x", "?")
    initial = screen.expect("Keybindings", "General")
    screen.press("j")
    screen.expect("Keybindings", absent=("General",))
    screen.press("k", "k")
    assert screen.expect("Keybindings", "General") == initial
    screen.press("/")
    screen.type_text(EDIT_TEXT)
    screen.expect(f"/ {EDIT_TEXT}", "No matching shortcuts")
    screen.press("Escape")
    screen.expect("Search commands or shortcuts", absent=(f"/ {EDIT_TEXT}",))
    screen.press("/")
    screen.type_text("Ctrl+P")
    screen.expect("Select previous item", absent=("Select next item",))
    screen.press("Enter", "Escape")
    screen.expect(EDIT_TEXT, absent=("Keybindings",))


def verify(binary, directory, size, output):
    profile = directory / "profile"
    create_profile(profile)
    preferences = profile / "library" / "assistant" / "provider.json"
    preferences.parent.mkdir()
    preferences.write_text(json.dumps({"provider": "codex", "model": "gpt-6.2-sol", "key_source": "saved"}))
    screen = Screen(directory)

    def save(name):
        if output is not None:
            (output / f"{name}.ansi").write_text(screen.capture(color=True))

    width, height = size
    try:
        launch = shlex.join([str(binary), str(profile)])
        screen.tmux("new-session", "-d", "-s", SESSION, "-x", str(width), "-y", str(height), launch)
        exercise_workspace(screen, save)
        exercise_selectors(screen, save)
        assert json.loads(preferences.read_text())["model"] == "gpt-6.1-sol"
        exercise_discover_and_help(screen, save)
    finally:
        screen.tmux("kill-server", check=False)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--captures", type=Path, help="Write safe fixture screens as ANSI text")
    args = parser.parse_args()
    feed = (ROOT / "tests/fixtures/arxiv/papers.xml").read_text()
    summary = "An earlier study of galaxy populations."
    body = "Neighboring galaxies trace local density and reveal how the populations cluster. " * 32
    feed = feed.replace(summary, f"{summary} {body}Fixture conclusion.")

    with tempfile.TemporaryDirectory(prefix="dactyl-vim-", dir="/tmp") as temporary:
        directory = Path(temporary)
        binary = build_fixture_runner(directory, discovery_feed=feed)
        for label, size in LAYOUTS.items():
            capture_directory = args.captures / label if args.captures is not None else None
            if capture_directory is not None:
                capture_directory.mkdir(parents=True, exist_ok=True)
            verify(binary, directory / label, size, capture_directory)
            print(f"{label} {size[0]}x{size[1]} passed")
