"""Exercise Discover and the visible PDF through a private Herdr inside tmux.

Set DACTYL_GHOSTTY_SURFACE to the local windowless Ghostty harness to check
rendered PNG frames with FFmpeg. The default run checks tmux's composed cells.
"""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import select
import shlex
import shutil
import subprocess
import time

from pdf_terminal import ROOT, TIMEOUT, build_fixture_runner, run_in_pty, terminal_environment

PAPER_ID = "2611.38447v1"
PAPER_TITLE = "CaDiS graphics fixture"
FEED = """<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <id>https://arxiv.org/abs/2611.38447v1</id>
    <title>CaDiS graphics fixture</title>
    <summary>A local two-page graphics fixture with different figures on each page.</summary>
    <published>2026-11-30T00:00:00Z</published>
    <updated>2026-11-30T00:00:00Z</updated>
    <author><name>Fixture Author</name></author>
    <category term="eess.AS"/>
    <link title="pdf" type="application/pdf" href="https://arxiv.org/pdf/2611.38447v1"/>
  </entry>
</feed>
"""
COLUMNS, ROWS = 154, 45
GHOSTTY_WIDTH, GHOSTTY_HEIGHT = 1390, 920
# The fixture is the only red rectangle in the monochrome reader.
MIN_RED_PIXELS = 1_000
MIN_RED_CELLS = 35
RGB_COLOR = re.compile(r"\x1b\[(?:38|48);2;(\d+);(\d+);(\d+)m|([^\x1b]+)|\x1b\[[\d;:]*m")


def red(rgb):
    r, g, b = rgb
    return r > 110 and r > 2 * max(g, b)


def red_cells(screen):
    red_style = False
    count = 0
    for match in RGB_COLOR.finditer(screen):
        if match[1] is not None:
            red_style = red(tuple(map(int, match.groups()[:3])))
        elif match[4] is None:
            red_style = False
        elif red_style:
            count += len(match[4])

    return count


def eventually(observe, matches, label):
    deadline = time.monotonic() + TIMEOUT
    while time.monotonic() < deadline:
        value = observe()
        if matches(value):
            return value
        time.sleep(0.06)

    raise AssertionError(f"{label}. Last observation was {value!r}")


def private_environment(directory):
    env = terminal_environment("xterm-256color")
    for name in tuple(env):
        if name.startswith(("HERDR_", "TMUX_")):
            del env[name]

    env.update(
        HOME=str(directory),
        SHELL="/bin/sh",
        XDG_CONFIG_HOME=str(directory / "config"),
        XDG_DATA_HOME=str(directory / "data"),
        XDG_STATE_HOME=str(directory / "state"),
        XDG_CACHE_HOME=str(directory / "cache"),
        HERDR_CONFIG_PATH=str(directory / "herdr.toml"),
        HERDR_SOCKET_PATH=str(directory / "h.sock"),
        HERDR_STATE_PATH=str(directory / "herdr-state.json"),
    )
    Path(env["HERDR_CONFIG_PATH"]).write_text(
        'onboarding = false\n'
        '[terminal]\n'
        'kitty_graphics = true\n'
        'default_shell = "/bin/sh"\n'
        'shell_mode = "non_login"\n'
        '[ui]\n'
        'sidebar_start_collapsed = true\n',
    )

    return env


@contextmanager
def launch_host(tmux, environment, directory, ghostty):
    if not ghostty:
        with run_in_pty(tmux, environment, ROWS, COLUMNS):
            yield None
        return

    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg:
        raise RuntimeError("The windowless Ghostty smoke requires FFmpeg on PATH")

    # Ghostty launches via login on macOS, so set the private shell environment again.
    private_vars = ("HOME", "SHELL", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME")
    private_launch = ["/usr/bin/env", *(f"{name}={environment[name]}" for name in private_vars), *tmux]

    with (directory / "ghostty.log").open("w") as log, subprocess.Popen(
        [ghostty, shlex.join(private_launch), str(GHOSTTY_WIDTH), str(GHOSTTY_HEIGHT)],
        env=environment,
        cwd=directory,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=log,
        text=True,
    ) as process:
        def reply():
            if not select.select([process.stdout], [], [], TIMEOUT)[0]:
                raise TimeoutError("Windowless Ghostty did not reply")
            return process.stdout.readline().strip()

        def ask(command):
            process.stdin.write(command + "\n")
            process.stdin.flush()
            return reply()

        def snapshot():
            path = directory / "frame.png"
            assert ask(f"snapshot {path}") == "OK"

            # Crop to the reader body, excluding the status bars, sidebar, and heading.
            image = subprocess.check_output(
                [ffmpeg, "-v", "error", "-i", str(path), "-vf", "crop=510:640:300:140",
                 "-f", "rawvideo", "-pix_fmt", "rgb24", "-"],
                timeout=TIMEOUT,
            )
            rgb = iter(image)
            return sum(red(pixel) for pixel in zip(rgb, rgb, rgb, strict=True))

        try:
            assert reply() == "READY"
            yield snapshot
        finally:
            if process.poll() is None:
                try:
                    process.stdin.write("exit\n")
                    process.stdin.flush()
                    process.wait(timeout=TIMEOUT)
                except (OSError, subprocess.TimeoutExpired):
                    process.kill()
                    process.wait(timeout=TIMEOUT)


def test_nested_herdr_retains_visible_pdf_pixels(directory):
    directory = directory.resolve()
    directory.mkdir()
    source = directory / "source"
    source.mkdir()
    binary = build_fixture_runner(source, FEED)
    profile = directory / "profile"
    cache = profile / "pdf"
    cache.mkdir(parents=True)
    (profile / "library").mkdir()
    shutil.copyfile(ROOT / "tests/fixtures/graphics-pages.pdf", cache / f"{PAPER_ID}.pdf")

    env = private_environment(directory)
    ghostty = os.environ.get("DACTYL_GHOSTTY_SURFACE")
    tmux = [shutil.which("tmux"), "-S", str(directory / "t.sock"), "-f", "/dev/null"]
    herdr_binary = shutil.which("herdr")

    def run(command, *args, check=True):
        result = subprocess.run(
            [*command, *args], env=env, capture_output=True, text=True, timeout=TIMEOUT,
        )
        if check and result.returncode:
            raise RuntimeError(f"{command} {args} failed: {result.stderr.strip()}")
        return result.stdout.strip()

    def herdr(*args, check=True):
        return run([herdr_binary], *args, check=check)

    def outer_red_cells():
        return red_cells(run(tmux, "capture-pane", "-pe", "-t", "reader"))

    # A named socket, empty tmux config and explicit Herdr config keep the user's sessions untouched.
    host = [*tmux, "new-session", "-s", "reader", herdr_binary]
    with launch_host(host, env, directory, ghostty) as snapshot:
        try:
            eventually(
                lambda: Path(env["HERDR_SOCKET_PATH"]).is_socket(),
                bool,
                "The private Herdr server did not start",
            )
            assert run(tmux, "show-options", "-Apv", "allow-passthrough") == "off"
            workspace = json.loads(
                herdr("workspace", "create", "--cwd", str(directory), "--label", "PDF smoke", "--focus"),
            )["result"]
            pane = workspace["root_pane"]["pane_id"]

            def screen():
                return herdr("pane", "read", pane, "--source", "visible")

            def expect(*text):
                eventually(screen, lambda frame: all(word in frame for word in text), f"Missing {text}")

            herdr("pane", "run", pane, shlex.join([str(binary), str(profile)]))
            expect("Saved papers", "Browse arXiv")
            assert outer_red_cells() < MIN_RED_CELLS
            herdr("pane", "send-keys", pane, "Ctrl+x", "n")
            expect("Discover", "Categories")
            herdr("pane", "send-keys", pane, "f", "Ctrl+u")
            herdr("pane", "send-text", pane, "eess.AS")
            herdr("pane", "send-keys", pane, "Enter", "Enter")
            expect("eess.AS", "Recent", PAPER_TITLE)

            def visible_page(label):
                expect("Page 1 / 2", PAPER_TITLE)
                if snapshot:
                    pixels = eventually(snapshot, lambda count: count >= MIN_RED_PIXELS, label)
                    print(f"{label} had {pixels} red Ghostty pixels")
                else:
                    eventually(outer_red_cells, lambda count: count >= MIN_RED_CELLS, label)

            observe_red = snapshot or outer_red_cells
            minimum_red = MIN_RED_PIXELS if snapshot else MIN_RED_CELLS

            def page_hidden(label):
                eventually(observe_red, lambda count: count < minimum_red, label)

            herdr("pane", "send-keys", pane, "Enter")
            visible_page("PDF pixels on first open")

            herdr("pane", "send-keys", pane, "Ctrl+x", "n")
            expect("Recent", "Categories")
            herdr("pane", "send-keys", pane, "Escape")
            visible_page("PDF pixels after returning from Discover")

            herdr("workspace", "create", "--cwd", str(directory), "--label", "Other workspace", "--focus")
            page_hidden("PDF pixels still showing in the other Herdr workspace")
            reader_pane = json.loads(herdr("pane", "get", pane))["result"]["pane"]
            herdr("workspace", "focus", reader_pane["workspace_id"])
            visible_page("PDF pixels after switching Herdr workspaces")

            run(tmux, "new-window", "-d", "-n", "away", "/bin/sh")
            run(tmux, "select-window", "-t", "reader:away")
            page_hidden("PDF pixels still showing in the other tmux window")
            run(tmux, "select-window", "-t", "reader:0")
            visible_page("PDF pixels after switching tmux windows")
        finally:
            herdr("server", "stop", check=False)
            run(tmux, "kill-server", check=False)
