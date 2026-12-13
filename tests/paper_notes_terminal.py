"""Exercise native notes with an isolated library in a detached tmux server."""

import fcntl
import os
from pathlib import Path
import re
import shlex
import signal
import shutil
import subprocess
import tempfile
import time

from pdf_terminal import PAPER_ID, TIMEOUT, build_fixture_runner, create_profile, terminal_environment

TMUX = shutil.which("tmux")
SESSION = "notes"
POLL_INTERVAL = 0.04
CHAT_DRAFT = "What changed on page 2?"
ORIGINAL = "# Figure notes\n"
MARKDOWN = """# Figure notes

- Compare the **blue curve** (λ).
- Consult [PDF p. 2] and *record the slope*.

```python
    slope = (y2 - y1) / dx
```

$$
\\frac{a}{b}
$$

```mermaid
graph LR
    A[Sample] --> B[Result]
```

"""
LONG_NOTES = MARKDOWN + "\n\n".join(f"## Observation {i:02}" for i in range(1, 25)) + "\n"
# tmux emits style changes as ANSI Select Graphic Rendition sequences.
SGR = re.compile(r"\x1b\[([0-9;]*)m")


class Screen:
    def __init__(self, runner, directory, *, rows=26):
        self.rows = rows
        self.profile = directory / "profile"
        create_profile(self.profile, page=2)
        self.note = self.profile / "library" / "notes" / f"{PAPER_ID}.notes.md"
        self.note.parent.mkdir(exist_ok=True)

        bin_path = directory / "bin"
        bin_path.mkdir()
        for program in ("pdfinfo", "pdftoppm", "pdftotext", "stty"):
            executable = shutil.which(program)
            assert executable, f"{program} is required"
            (bin_path / program).symlink_to(executable)

        self.command = [TMUX, "-S", str(directory / "tmux.sock"), "-f", "/dev/null"]
        self.environment = terminal_environment("xterm-256color")
        self.environment["SHELL"] = "/bin/sh"
        self.recovery_dir = directory / "recovery"
        self.recovery_dir.mkdir()
        self.environment["TMPDIR"] = str(self.recovery_dir)
        for name in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "CODEX_API_KEY"):
            self.environment.pop(name, None)
        for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
            self.environment[name] = "http://127.0.0.1:9"
        self.environment.pop("NO_PROXY", None)
        self.environment.pop("no_proxy", None)

        app = [str(runner), str(self.profile)]
        if Path("/usr/bin/sandbox-exec").is_file():
            app = ["/usr/bin/sandbox-exec", "-p", "(version 1) (allow default) (deny network*)", *app]
        path = shlex.quote(str(bin_path))
        self.pid_file = directory / "app.pid"
        pid_file = shlex.quote(str(self.pid_file))
        run = shlex.join(["/bin/sh", "-c", f'echo "$$" > {pid_file}; exec {shlex.join(app)}'])
        self.launch = (
            f"export PATH={path}; tty_state=$(stty -g); {run}; "
            'printf "Dactyl exited %s\n" "$?"; '
            'test "$tty_state" = "$(stty -g)" && echo "Terminal restored"; exec /bin/cat'
        )

    def tmux(self, *args, check=True):
        return subprocess.run(
            [*self.command, *args],
            env=self.environment,
            capture_output=True,
            text=True,
            timeout=TIMEOUT,
            check=check,
        ).stdout

    def __enter__(self):
        self.tmux("new-session", "-d", "-s", SESSION, "-x", "130", "-y", str(self.rows), self.launch)
        return self

    def __exit__(self, *_):
        self.tmux("kill-server", check=False)

    def keys(self, *keys):
        self.tmux("send-keys", "-t", SESSION, *keys)

    def paste(self, text):
        self.tmux("set-buffer", "--", text)
        self.tmux("paste-buffer", "-d", "-r", "-p", "-t", SESSION)

    def resize(self, columns, rows):
        self.tmux("resize-window", "-t", SESSION, "-x", str(columns), "-y", str(rows))

    def capture(self, *, styles=False):
        flag = "-e" if styles else "-N"
        return self.tmux("capture-pane", flag, "-pt", SESSION)

    def expect(self, *markers, alternative=None):
        deadline = time.monotonic() + TIMEOUT
        while time.monotonic() < deadline:
            visible = self.capture()
            if all(marker in visible for marker in markers) or (alternative and alternative in visible):
                return visible

            time.sleep(POLL_INTERVAL)

        raise AssertionError(f"Expected {markers!r}. Terminal:\n{visible}")

    def expect_note(self, expected):
        deadline = time.monotonic() + TIMEOUT
        while time.monotonic() < deadline:
            if self.note.exists() and self.note.read_bytes() == expected.encode():
                return

            time.sleep(POLL_INTERVAL)

        saved = self.note.read_bytes() if self.note.exists() else None
        raise AssertionError(f"Unexpected sidecar content: {saved!r}")

    def open_paper(self):
        self.expect("PDF terminal fixture")
        self.keys("C-x", "p", "Enter")
        self.expect("Page 2 / 2", "▀")

    def open_notes(self):
        self.keys("C-x", "m")

        # Both tabs are always visible. Wait for Notes to own input before pasting.
        deadline = time.monotonic() + TIMEOUT
        while time.monotonic() < deadline:
            for row in self.capture(styles=True).splitlines():
                header = SGR.sub("", row)
                if "AI Chat  |  Notes" in header and is_bold(row, "Notes"):
                    assert "Ctrl-x m" not in header, header
                    return

            time.sleep(POLL_INTERVAL)

        raise AssertionError(f"Notes did not become active. Terminal:\n{self.capture()}")

    def enable_vim(self):
        self.keys("C-x", "s")
        self.expect("Input mode")
        self.keys("Right", "Tab", "Tab", "Enter")
        self.expect("VIM NORMAL")

    def click(self, label):
        x, y = self.locate(label)
        data = f"\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m".encode()
        self.tmux("send-keys", "-H", "-t", SESSION, *data.hex(" ").split())

    def wheel_up(self, inside):
        x, y = self.locate(inside)
        data = f"\x1b[<64;{x};{y}M".encode()
        self.tmux("send-keys", "-H", "-t", SESSION, *data.hex(" ").split())

    def locate(self, label):
        for y, row in enumerate(self.capture().splitlines(), start=1):
            index = row.find(label)
            if index != -1:
                return index + 1, y

        raise AssertionError(f"Could not locate {label!r}")

    def exit_dactyl(self):
        self.keys("C-x", "q")
        confirmation = "Quit Dactyl?"
        visible = self.expect("Dactyl exited 0", "Terminal restored", alternative=confirmation)
        if confirmation in visible:
            self.keys("Right", "Enter")
            self.expect("Dactyl exited 0", "Terminal restored")


def is_bold(capture, phrase):
    bold = False
    before, remainder = capture.split(phrase, 1)
    assert remainder, capture

    for match in SGR.finditer(before):
        for code in match[1].split(";"):
            if code in ("", "0", "22"):
                bold = False
            elif code == "1":
                bold = True

    return bold


def assert_bold(capture, phrase):
    assert is_bold(capture, phrase), f"Expected bold text for {phrase!r}: {capture!r}"


def test_transferred_note_reopens_without_the_cached_sidecar(runner, directory):
    screen = Screen(runner, directory)
    sidecar = screen.profile / "pdf" / screen.note.name
    original = "# Evidence\n\nCompare slopes [PDF p. 2]."
    addition = "\nRepeat with control."
    sidecar.write_text(original)

    with screen:
        screen.open_paper()
        assert not screen.note.exists()
        screen.open_notes()
        screen.expect("# Evidence", "Compare slopes")
        screen.expect_note(original)

        screen.keys("M->", "End")
        screen.paste(addition)
        screen.expect_note(original + addition)
        assert sidecar.read_text() == original
        screen.exit_dactyl()

    # Remove just the fixture sidecar so the reader can still open its offline PDF.
    sidecar.unlink()
    with screen:
        screen.open_paper()
        screen.resize(58, 18)
        screen.open_notes()
        screen.expect("Compare slopes", "Repeat with control.")
        screen.expect_note(original + addition)
        screen.exit_dactyl()


def test_vim_notes_and_offline_reopen(runner, directory):
    screen = Screen(runner, directory, rows=30)
    with screen:
        screen.open_paper()
        screen.keys("C-j")
        screen.paste(CHAT_DRAFT)
        screen.expect("AI Chat  |  Notes", CHAT_DRAFT)

        screen.open_notes()
        screen.enable_vim()
        screen.paste(MARKDOWN)
        screen.keys("M-<")
        hybrid = screen.expect("VIM INSERT", "# Figure notes", "blue curve", "Page 2 / 2")
        assert "**blue curve**" not in hybrid
        assert "Ctrl+L" not in hybrid
        screen.expect_note(MARKDOWN)
        before = screen.note.stat()

        screen.keys("Escape")
        screen.expect("VIM NORMAL")
        screen.keys("j")
        rendered = screen.expect("VIM NORMAL", "Figure notes", "blue curve", "[PDF p. 2]", "slope =")
        assert "# Figure notes" not in rendered and "**blue curve**" not in rendered
        styled = screen.capture(styles=True)
        assert_bold(styled, "Figure notes")
        assert_bold(styled, "blue curve")
        assert before.st_mtime_ns == screen.note.stat().st_mtime_ns

        screen.keys("i", "M->", "End")
        screen.keys("!")
        screen.expect_note(MARKDOWN + "!")
        screen.keys("C-u")
        screen.expect_note(MARKDOWN)
        restored = screen.note.stat()
        assert before.st_mtime_ns != restored.st_mtime_ns

        screen.keys("C-x", "m")
        screen.expect(CHAT_DRAFT, "Page 2 / 2", "▀")
        assert restored.st_mtime_ns == screen.note.stat().st_mtime_ns
        screen.exit_dactyl()

    with screen:
        screen.open_paper()
        screen.open_notes()
        screen.expect("VIM NORMAL", "blue curve", "[PDF p. 2]", "Page 2 / 2")
        assert restored.st_mtime_ns == screen.note.stat().st_mtime_ns
        screen.expect_note(MARKDOWN)
        screen.exit_dactyl()


def test_compact_scroll_resize_and_paper_keys(runner, directory):
    with Screen(runner, directory) as screen:
        screen.note.write_text(LONG_NOTES)
        screen.open_paper()
        screen.resize(58, 18)
        screen.open_notes()
        screen.expect("# Figure notes")
        screen.keys("M->")
        screen.expect("Observation 24")
        screen.wheel_up("Observation 24")
        screen.expect("## Observation 24")
        screen.keys("M-<")
        screen.expect("# Figure notes")

        screen.resize(130, 26)
        screen.expect("Figure notes", "Page 2 / 2", "▀")
        screen.keys("C-x", "p", "Left")
        screen.expect("Page 1 / 2")
        screen.keys("C-j")
        screen.expect("# Figure notes")
        screen.expect_note(LONG_NOTES)
        screen.exit_dactyl()


def test_mode_header_clicks_keep_drafts_in_short_layout(runner, directory):
    with Screen(runner, directory) as screen:
        screen.open_paper()
        screen.keys("C-j")
        screen.paste(CHAT_DRAFT)
        screen.resize(30, 8)
        chat = screen.expect("AI Chat  |  Notes", CHAT_DRAFT)
        assert "Ctrl-x m" not in chat, chat

        screen.click("Notes")
        screen.expect("AI Chat  |  Notes")
        screen.paste("# Short draft")
        screen.expect("# Short draft")
        screen.click("Notes")
        notes = screen.expect("# Short draft")
        assert CHAT_DRAFT not in notes, notes

        screen.click("AI Chat  |  Notes")
        screen.expect(CHAT_DRAFT)
        screen.keys("C-x", "m")
        screen.expect("# Short draft")
        screen.expect_note("# Short draft")
        screen.exit_dactyl()


def test_busy_lock_keeps_the_draft_and_allows_retry(runner, directory):
    with Screen(runner, directory) as screen:
        screen.note.write_text(ORIGINAL)
        screen.open_paper()
        screen.open_notes()

        with (screen.note.parent / ".notes.lock").open("wb") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            screen.paste("Draft ")
            screen.expect("notes are locked", "Draft # Figure notes")
            screen.keys("C-x", "q")
            screen.expect("notes are locked", "Draft # Figure notes")
            screen.expect_note(ORIGINAL)
            screen.keys("C-z")
            screen.expect("Draft kept in notes")
            recovery, = screen.note.parent.glob(".dactyl-notes-*.md")
            assert recovery.read_text() == "Draft " + ORIGINAL

        screen.keys("C-s")
        screen.expect_note("Draft " + ORIGINAL)
        screen.exit_dactyl()


def test_sigterm_flushes_the_draft_and_restores_the_terminal(runner, directory):
    with Screen(runner, directory) as screen:
        screen.open_paper()
        screen.open_notes()
        screen.paste(MARKDOWN)
        screen.expect("A[Sample] --> B[Result]")
        os.kill(int(screen.pid_file.read_text()), signal.SIGTERM)
        screen.expect("Dactyl exited 0", "Terminal restored")
        screen.expect_note(MARKDOWN)


def test_recovery_uses_temp_if_notes_directory_fails(runner, directory):
    with Screen(runner, directory) as screen:
        screen.note.write_text(ORIGINAL)
        screen.open_paper()
        screen.open_notes()
        screen.expect("# Figure notes")

        notes = screen.note.parent
        retained_notes = notes.rename(notes.with_name("retained-notes"))
        notes.touch()
        screen.paste("Draft ")
        screen.expect("Could not save notes")

        screen.keys("C-z")
        screen.expect("Draft kept at")
        recovery, = screen.recovery_dir.glob(".dactyl-notes-*.md")
        assert recovery.read_text() == "Draft " + ORIGINAL
        assert (retained_notes / screen.note.name).read_text() == ORIGINAL
        screen.exit_dactyl()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="dactyl-notes-pty-", dir="/tmp") as temporary:
        directory = Path(temporary)
        runner = build_fixture_runner(directory)
        scenarios = [
            test_transferred_note_reopens_without_the_cached_sidecar,
            test_vim_notes_and_offline_reopen,
            test_compact_scroll_resize_and_paper_keys,
            test_mode_header_clicks_keep_drafts_in_short_layout,
            test_busy_lock_keeps_the_draft_and_allows_retry,
            test_sigterm_flushes_the_draft_and_restores_the_terminal,
            test_recovery_uses_temp_if_notes_directory_fails,
        ]
        for test in scenarios:
            test(runner, directory / test.__name__)
            print(f"{test.__name__} passed")
