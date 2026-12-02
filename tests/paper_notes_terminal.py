"""Exercise paper notes in a detached tmux server with its default settings."""

import fcntl
import os
from pathlib import Path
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
ORIGINAL = "# Figure notes\n"
EDIT = "- Compare the **blue curve** on page 2 (λ)."
UPDATED = ORIGINAL + EDIT + "\n"
CHAT_DRAFT = "What changed on page 2?"


class Screen:
    def __init__(self, runner, directory, *, editor=True, preview=True, pager=True):
        self.profile = directory / "profile"
        create_profile(self.profile, page=2)
        self.note = self.profile / "pdf" / f"{PAPER_ID}.notes.md"
        self.note.write_text(ORIGINAL)

        programs = ["pdfinfo", "pdftoppm", "pdftotext", "stty"]
        if editor:
            programs.append("nvim")
        if preview:
            programs.append("glow")
        if pager:
            programs.append("less")

        bin_path = directory / "bin"
        bin_path.mkdir()
        for program in programs:
            executable = shutil.which(program)
            if executable:
                (bin_path / program).symlink_to(executable)

        self.command = [TMUX, "-S", str(directory / "tmux.sock"), "-f", "/dev/null"]
        self.environment = terminal_environment("xterm-256color")
        self.environment["SHELL"] = "/bin/sh"
        for name in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "CODEX_API_KEY"):
            self.environment.pop(name, None)
        for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
            self.environment[name] = "http://127.0.0.1:9"
        self.environment.pop("NO_PROXY", None)
        self.environment.pop("no_proxy", None)

        app = shlex.join([str(runner), str(self.profile)])
        path = shlex.quote(str(bin_path))
        self.pid_file = directory / "app.pid"
        pid_file = shlex.quote(str(self.pid_file))
        run = shlex.join(["/bin/sh", "-c", f'echo "$$" > {pid_file}; exec {app}'])
        self.launch = (
            f"export PATH={path}; tty_state=$(stty -g); {run}; "
            'printf "Dactyl exited %s\\n" "$?"; '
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
        self.tmux("new-session", "-d", "-s", SESSION, "-x", "130", "-y", "26", self.launch)
        return self

    def __exit__(self, *_):
        self.tmux("kill-server", check=False)

    def keys(self, *keys):
        self.tmux("send-keys", "-t", SESSION, *keys)

    def type(self, text):
        self.tmux("send-keys", "-lt", SESSION, "--", text)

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
            if self.note.read_text() == expected:
                return

            time.sleep(POLL_INTERVAL)

        raise AssertionError(f"Unexpected sidecar content: {self.note.read_text()!r}")

    def open_paper(self):
        self.expect("PDF terminal fixture")
        self.keys("C-x", "p", "Enter")
        self.expect("Page 2 / 2", "▀")

    def open_notes(self):
        self.keys("C-x", "m")
        self.expect("Edit in Neovim", "Preview in Glow")

    def exit_dactyl(self):
        self.keys("C-x", "q")
        confirmation = "Quit Dactyl?"
        visible = self.expect("Dactyl exited 0", "Terminal restored", alternative=confirmation)
        if confirmation in visible:
            self.keys("Right", "Enter")
            self.expect("Dactyl exited 0", "Terminal restored")


def test_edit_preview_and_offline_reopen(runner, directory):
    screen = Screen(runner, directory)
    with screen:
        screen.open_paper()
        screen.keys("C-j")
        screen.type(CHAT_DRAFT)
        screen.expect(CHAT_DRAFT)

        screen.open_notes()
        screen.keys("e")
        screen.expect("# Figure notes")
        screen.keys("G", "o")
        screen.type(EDIT)
        screen.expect(EDIT)

        # The sidecar changes while the editor is still in Insert mode.
        screen.expect_note(UPDATED)
        screen.keys("Escape")
        screen.type(":q")
        screen.keys("Enter")
        screen.expect("Markdown notes", "Page 2 / 2", "▀")

        screen.keys("p")
        screen.expect("Compare the blue curve")
        styled = screen.capture(styles=True)
        assert "**" not in styled
        assert "\x1b[" in styled

        screen.keys("q")
        screen.expect("Markdown notes", "Page 2 / 2", "▀")
        screen.keys("C-x", "m")
        screen.expect(CHAT_DRAFT, "Page 2 / 2", "▀")
        screen.exit_dactyl()

    with screen:
        screen.open_paper()
        screen.open_notes()
        screen.keys("p")
        screen.expect("Compare the blue curve")
        screen.keys("q")
        screen.expect("Markdown notes")
        screen.exit_dactyl()


def test_conflict_preserves_the_saved_sidecar_and_the_edit(runner, directory):
    external_edit = "# Edited elsewhere\n"
    with Screen(runner, directory, preview=False) as screen:
        screen.open_paper()
        screen.open_notes()
        screen.keys("e")
        screen.expect("# Figure notes")

        screen.note.write_text(external_edit)
        screen.keys("G", "o")
        screen.type(EDIT)
        screen.keys("Escape")
        screen.type(":wq")
        screen.keys("Enter")

        screen.expect("Notes changed on", "disk. Draft kept at")
        assert screen.note.read_text() == external_edit
        drafts = list(screen.note.parent.glob(".dactyl-notes-*/draft.notes.md"))
        assert len(drafts) == 1
        assert drafts[0].read_text() == UPDATED
        screen.exit_dactyl()


def test_busy_notes_lock_keeps_the_draft_and_restores_the_terminal(runner, directory):
    with Screen(runner, directory, preview=False) as screen:
        screen.open_paper()
        screen.open_notes()
        screen.keys("e")
        screen.expect("# Figure notes")

        with (screen.note.parent / ".notes.lock").open("wb") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            screen.keys("G", "o")
            screen.type(EDIT)
            screen.keys("Escape")
            screen.type(":wq")
            screen.keys("Enter")

            screen.expect("Notes are locked", "Draft kept at")
            assert screen.note.read_text() == ORIGINAL

        draft, = screen.note.parent.glob(".dactyl-notes-*/draft.notes.md")
        assert draft.read_text() == UPDATED
        screen.exit_dactyl()


def test_snapshot_failure_commits_the_completed_draft(runner, directory):
    with Screen(runner, directory, preview=False) as screen:
        screen.open_paper()
        screen.open_notes()
        screen.keys("e")
        screen.expect("# Figure notes")

        stage, = screen.note.parent.glob(".dactyl-notes-*")
        (stage / "autosave.md.next").mkdir()
        screen.keys("G", "o")
        screen.type(EDIT)
        screen.keys("Escape")
        screen.type(":wq")
        screen.keys("Enter")

        screen.expect("Markdown notes")
        screen.expect_note(UPDATED)
        screen.exit_dactyl()


def test_sigterm_saves_the_edit_and_restores_the_terminal(runner, directory):
    with Screen(runner, directory, preview=False) as screen:
        screen.open_paper()
        screen.open_notes()
        screen.keys("e")
        screen.expect("# Figure notes")

        screen.keys("G", "o")
        screen.type(EDIT)
        screen.expect(EDIT)
        os.kill(int(screen.pid_file.read_text()), signal.SIGTERM)

        screen.expect("Dactyl exited 0", "Terminal restored")
        screen.expect_note(UPDATED)


def test_missing_pager_has_recovery_feedback(runner, directory):
    with Screen(runner, directory, editor=False, pager=False) as screen:
        screen.open_paper()
        screen.open_notes()
        screen.keys("p")
        screen.expect("Install less", "Page 2 / 2")
        screen.exit_dactyl()


def test_missing_tools_restore_input(runner, directory):
    with Screen(runner, directory, editor=False, preview=False) as screen:
        screen.open_paper()
        screen.open_notes()
        screen.keys("e")
        screen.expect("Install nvim", "Page 2 / 2")
        screen.keys("p")
        screen.expect("Install glow", "Page 2 / 2")
        screen.keys("C-x", "m")
        screen.type(CHAT_DRAFT)
        screen.expect(CHAT_DRAFT)
        assert screen.note.read_text() == ORIGINAL
        screen.exit_dactyl()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="dactyl-notes-pty-", dir="/tmp") as temporary:
        directory = Path(temporary)
        runner = build_fixture_runner(directory)
        scenarios = [test_missing_tools_restore_input]
        if shutil.which("nvim"):
            scenarios.extend([
                test_conflict_preserves_the_saved_sidecar_and_the_edit,
                test_busy_notes_lock_keeps_the_draft_and_restores_the_terminal,
                test_snapshot_failure_commits_the_completed_draft,
                test_sigterm_saves_the_edit_and_restores_the_terminal,
            ])
        else:
            print("Skipped conflict test. nvim is required.")

        if shutil.which("glow"):
            scenarios.append(test_missing_pager_has_recovery_feedback)

        if all(shutil.which(tool) for tool in ("nvim", "glow", "less")):
            scenarios.append(test_edit_preview_and_offline_reopen)
        else:
            print("Skipped edit and preview test. nvim, glow and less are required.")

        for test in scenarios:
            test(runner, directory / test.__name__)
            print(f"{test.__name__} passed")
