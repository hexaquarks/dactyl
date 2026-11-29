"""Drive the reader in a PTY and check the pixels sent over the Kitty protocol."""

import base64
from contextlib import contextmanager
import json
import os
from pathlib import Path
import pty
import re
import select
import shlex
import shutil
import subprocess
import sys
import tempfile
import termios
import time
import zlib

ROOT = Path(__file__).resolve().parents[1]
PAPER_ID = "2501.01234v1"
TIMEOUT = 10
WIDE_LAYOUT_COLUMNS = 88
SCROLL_STEPS = 8
PROBE = b"\x1b[5n"
KITTY_REPLY = b"\x1b_Gi=31;OK\x1b\\\x1b_Gi=32;OK\x1b\\\x1b[6;24;14t\x1b[0n"
STATUS_REPLY = b"\x1b[0n"
KITTY_COMMAND = re.compile(rb"\x1b_G([^;]*);([A-Za-z0-9+/=]*)\x1b\\")
KITTY_PLACEHOLDER = "\U0010EEEE".encode()
FRAME_END = b"\x1b[?2026l"
LEAVE_SCREEN = b"\x1b[?1049l"
DOWN = b"\x1b[B"


def build_fixture_runner(directory):
    # Run the production event loop with an isolated library and PDF cache.
    source = (ROOT / "src/main.rs").read_text()
    local = "let mut workspace = Workspace::local()?;"
    isolated = """let profile = std::path::PathBuf::from(std::env::args_os().nth(1).unwrap());
    let mut workspace = Workspace::with_profile(profile.join("library"), profile.join("pdf"))?;"""
    assert source.count(local) == 1
    (directory / "main.rs").write_text(source.replace(local, isolated))
    (directory / "Cargo.toml").write_text(f"""
[package]
name = "dactyl-pdf-terminal-fixture"
version = "0.0.0"
edition = "2024"

[[bin]]
name = "dactyl-pdf-terminal-fixture"
path = "main.rs"

[dependencies]
dactyl = {{ path = {json.dumps(str(ROOT))} }}
crossterm = "0.29"
ratatui = {{ version = "0.30.2", default-features = false, features = ["crossterm_0_29"] }}
signal-hook = {{ version = "0.3", default-features = false }}
""")
    shutil.copyfile(ROOT / "Cargo.lock", directory / "Cargo.lock")
    target = ROOT / "target"
    subprocess.run(
        ["cargo", "build", "--offline", "--manifest-path", str(directory / "Cargo.toml"),
         "--target-dir", str(target)],
        check=True,
    )
    return target / "debug" / "dactyl-pdf-terminal-fixture"


def create_profile(directory, page=1, wrapped_line=0):
    (directory / "library").mkdir(parents=True)
    (directory / "pdf").mkdir()
    record = directory / "library" / f"{PAPER_ID}.json"
    record.write_text(json.dumps({
        "paper": {
            "id": {"arxiv_id": "2501.01234", "version": 1},
            "title": "PDF terminal fixture",
            "authors": ["Fixture author"],
            "summary": "Local fixture",
            "categories": ["astro-ph.GA"],
            "pdf_url": "offline",
            "published_at": [1970, 1, 0, 0, 0, 0, 0, 0, 0],
        },
        "position": {"page": page, "line": 0, "wrapped_line": wrapped_line},
    }))
    shutil.copyfile(ROOT / "tests/fixtures/graphics-pages.pdf", directory / "pdf" / f"{PAPER_ID}.pdf")
    return record


def graphic(data, frame_end=FRAME_END):
    chunks = []
    for command in KITTY_COMMAND.finditer(data):
        fields = dict(item.split(b"=", 1) for item in command[1].split(b",") if b"=" in item)
        if fields.get(b"a") == b"T":
            header = fields
            chunks = [command[2]]
        elif chunks and b"m" in fields:
            chunks.append(command[2])

        if chunks and fields.get(b"m") == b"0" and frame_end in data[command.end():]:
            pixels = b"".join(base64.b64decode(chunk) for chunk in chunks)
            if header.get(b"o") == b"z":
                pixels = zlib.decompress(pixels)

            assert len(pixels) == int(header[b"s"]) * int(header[b"v"]) * 4
            return pixels

    return None


class Terminal:
    def __init__(self, fd):
        self.fd = fd

    def send(self, keys):
        os.write(self.fd, keys)

    def wait(self, match):
        output = bytearray()
        deadline = time.monotonic() + TIMEOUT
        condition = match if callable(match) else lambda data: match in data
        while time.monotonic() < deadline:
            remaining = max(0, deadline - time.monotonic())
            ready, _, _ = select.select([self.fd], [], [], remaining)
            if ready:
                output.extend(os.read(self.fd, 65536))
                if condition(output):
                    return bytes(output)

        tail = bytes(output[-2000:])
        raise AssertionError(f"Expected terminal output was missing. Capture ends with {tail!r}")

    def image(self):
        return graphic(self.wait(graphic))

    def quit(self):
        self.send(b"q")
        self.wait(LEAVE_SCREEN)


@contextmanager
def launch(binary, profile, rows=17, columns=108, herdr=False, shim=None):
    environment = os.environ.copy()
    for name in ("HERDR_PANE_ID", "NO_COLOR", "TMUX", "TMUX_PANE"):
        environment.pop(name, None)
    environment.update(TERM="xterm-kitty", TERM_PROGRAM="dactyl-pty")
    if herdr:
        environment.update(HERDR_PANE_ID="test:p1", TERM="xterm-256color", TERM_PROGRAM="herdr")
    if shim:
        environment["PATH"] = f"{shim}{os.pathsep}{environment['PATH']}"

    with run_in_pty([binary, profile], environment, rows, columns) as (terminal, process):
        if not herdr:
            terminal.wait(PROBE)
            terminal.send(KITTY_REPLY)

        wide = columns >= WIDE_LAYOUT_COLUMNS
        initial = b"PDF terminal fixture" if wide else b"Dashboard"
        start = terminal.wait(lambda data: initial in data and FRAME_END in data)
        assert PROBE not in start

        terminal.send(b"\t")
        if not wide:
            terminal.wait(b"PDF terminal fixture")
        terminal.send(b"\r")

        yield terminal
        assert process.wait(timeout=TIMEOUT) == 0


@contextmanager
def run_in_pty(command, environment, rows, columns):
    master, slave = pty.openpty()
    try:
        termios.tcsetwinsize(slave, (rows, columns))
        with subprocess.Popen(
            command, stdin=slave, stdout=slave, stderr=slave, env=environment,
        ) as process:
            try:
                yield Terminal(master), process
            finally:
                if process.poll() is None:
                    process.kill()
    finally:
        os.close(master)
        os.close(slave)


def test_retry(binary, profile):
    create_profile(profile, page=2)
    shim = profile / "shim"
    shim.mkdir()
    fail = shim / "fail-once"
    fail.touch()
    poppler = shutil.which("pdftoppm")
    wrapper = shim / "pdftoppm"
    wrapper.write_text(
        f"#!/bin/sh\nif [ -e {shlex.quote(str(fail))} ]; then\n"
        f'  rm -- {shlex.quote(str(fail))}\n  exit 29\nfi\nexec {shlex.quote(poppler)} "$@"\n'
    )
    wrapper.chmod(0o755)

    with launch(binary, profile, rows=8, columns=50, shim=shim) as terminal:
        failure = terminal.wait(lambda data: b"PDF view unavailable" in data and FRAME_END in data)
        assert b"29" in failure, failure
        assert b"r Retry" in failure, failure

        terminal.send(b"r")
        retried = terminal.wait(graphic)
        assert b"Opening PDF" not in retried

        terminal.send(b"v")
        terminal.wait(b"Landscape page")
        terminal.quit()


def test_resume(binary, profile):
    record = create_profile(profile, wrapped_line=1)
    with launch(binary, profile) as terminal:
        first = terminal.image()
        for _ in range(SCROLL_STEPS):
            terminal.send(DOWN)
            scrolled = terminal.image()
        assert scrolled != first
        terminal.send(b"s")
        terminal.wait(FRAME_END)
        terminal.quit()

    position = json.loads(record.read_text())["position"]
    assert position["wrapped_line"] == 1
    assert position.get("pdf_scroll_row", 0) == SCROLL_STEPS, position

    with launch(binary, profile) as terminal:
        assert terminal.image() == scrolled
        terminal.send(b"v")
        terminal.wait(b"Portrait page")
        terminal.send(b"v")
        assert terminal.image() == scrolled
        terminal.quit()


def test_herdr_opt_in(binary, profile):
    create_profile(profile, page=2)
    with launch(binary, profile, herdr=True) as terminal:
        first = terminal.wait(b"Landscape page")
        assert PROBE not in first and graphic(first) is None

        terminal.send(b"v")
        terminal.wait(PROBE)
        terminal.send(STATUS_REPLY)
        terminal.wait(b"Kitty graphics")

        terminal.send(b"v")
        terminal.wait(PROBE)
        terminal.send(KITTY_REPLY)
        terminal.image()
        terminal.send(b"v")
        terminal.wait(b"Landscape page")
        terminal.quit()


def test_tmux_passthrough(binary, profile):
    create_profile(profile)
    config = profile / "tmux.conf"
    config.write_text(
        'set-option -g allow-passthrough all\nset-option -g terminal-features "xterm*:RGB"\n'
    )
    environment = os.environ.copy()
    for name in ("HERDR_PANE_ID", "NO_COLOR", "TMUX", "TMUX_PANE"):
        environment.pop(name, None)
    environment.update(TERM="xterm-256color", TERM_PROGRAM="dactyl-pty")

    for inherited, setting in ((True, "all"), (False, "off")):
        base = ["tmux", "-L", f"dactyl-pdf-pty-{os.getpid()}-{setting}", "-f", str(config)]
        command = shlex.join([str(binary), str(profile)])
        command += '; printf "\\nDACTYL_EXIT=%s\\n" "$?"; IFS= read -r unused'
        if not inherited:
            command = 'tmux set-option -p -t "$TMUX_PANE" allow-passthrough off; ' + command

        try:
            with run_in_pty([*base, "new-session", "-s", "graphics", command],
                            environment, rows=20, columns=108) as (terminal, process):
                if inherited:
                    terminal.wait(PROBE)
                    terminal.send(KITTY_REPLY)

                start = terminal.wait(b"PDF terminal fixture")
                assert PROBE not in start
                assert_tmux_passthrough(base, setting, inherited)

                terminal.send(b"\t\r")
                if inherited:
                    terminal.wait(lambda data: graphic(data, frame_end=KITTY_PLACEHOLDER))
                else:
                    fallback = terminal.wait(b"Portrait page")
                    assert graphic(fallback) is None

                terminal.send(b"q")
                terminal.wait(b"DACTYL_EXIT=0")
                assert_tmux_passthrough(base, setting, inherited)

                terminal.send(b"\r")
                terminal.wait(b"[exited]")
                assert process.wait(timeout=TIMEOUT) == 0
        finally:
            subprocess.run([*base, "kill-server"], capture_output=True)


def assert_tmux_passthrough(base, setting, inherited):
    option = ["-p", "-v", "-t", "graphics:0.0", "allow-passthrough"]
    local_setting = subprocess.check_output([*base, "show-options", *option], text=True).strip()
    assert local_setting == ("" if inherited else "off")

    effective_setting = subprocess.check_output(
        [*base, "show-options", "-A", *option], text=True,
    ).strip()
    assert effective_setting == setting


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="dactyl-pdf-pty-") as temporary:
        directory = Path(temporary)
        runner = build_fixture_runner(directory)
        for test in (test_retry, test_resume, test_herdr_opt_in, test_tmux_passthrough):
            if sys.argv[1:] and test.__name__ not in sys.argv[1:]:
                continue

            if test == test_tmux_passthrough and not shutil.which("tmux"):
                print("test_tmux_passthrough skipped. tmux is unavailable.")
                continue

            test(runner, directory / test.__name__)
            print(f"{test.__name__} passed")
