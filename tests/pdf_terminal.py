"""Drive the reader in a PTY and check the pixels sent over the Kitty protocol.

For release checks, pass --release followed by the flags from pdf_pixel_smoke.py --help.
"""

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
import signal
import subprocess
import sys
import tempfile
import termios
import time
import zlib
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
PAPER_ID = "2501.01234v1"
TIMEOUT = 10
PTY_SHUTDOWN_GRACE_SECONDS = 1
PTY_GROUP_RETRY_SECONDS = 0.02
SCROLL_STEPS = 8
# Saved papers can finish drawing its 12-column thumbnail while the reader opens.
MIN_READER_COLUMNS = 20
PROBE = b"\x1b[5n"
KITTY_REPLY = b"\x1b_Gi=31;OK\x1b\\\x1b_Gi=32;OK\x1b\\\x1b[6;24;14t\x1b[0n"
STATUS_REPLY = b"\x1b[0n"
KITTY_WITHOUT_CELL_SIZE = KITTY_REPLY.replace(b"\x1b[6;24;14t", b"")
KITTY_COMMAND = re.compile(rb"\x1b_G([^;]*);([A-Za-z0-9+/=]*)\x1b\\")
KITTY_PLACEHOLDER = "\U0010EEEE".encode()
FRAME_END = b"\x1b[?2026l"
LEAVE_SCREEN = b"\x1b[?1049l"
DOWN = b"\x1b[B"
UP = b"\x1b[A"
RIGHT = b"\x1b[C"
PAN_STEP_COLUMNS = 4
FOCUS_CHAT = b"\x0a"
BACKSPACE = b"\x7f"
CTRL_WHEEL_UP_PAPER = b"\x1b[<80;50;10M"
WHEEL_LEFT_PAPER = b"\x1b[<66;50;10M"
WHEEL_RIGHT_PAPER = b"\x1b[<67;50;10M"
WHEEL_RIGHT_SIDEBAR = b"\x1b[<67;3;10M"
WHEEL_DOWN_PAPER = b"\x1b[<65;50;10M"
WHEEL_UP_PAPER = b"\x1b[<64;50;10M"
KITTY_COORDINATES = (ROOT / "src/page_graphics/kitty_diacritics.txt").read_text().rstrip()
# Height of page one of continuous-pages.pdf in the default Kitty fixture viewport.
FIRST_PAGE_ROWS = 83
SEAM_ROW = 78
FOCUS_PDF = b"\x18p"


def build_fixture_runner(directory, discovery_feed=None, *, source_root=ROOT, target=None, project_questions=False):
    # Run the production event loop with an isolated library and PDF cache.
    name = "didakt-pdf-terminal-fixture"
    features = []
    if project_questions:
        name = "didakt-questions-terminal-fixture"
        features.append("project-questions")

    source = (source_root / "src/main.rs").read_text()
    local = "let mut workspace = Workspace::local()?;"
    isolated = """let profile = std::path::PathBuf::from(std::env::args_os().nth(1).unwrap());
    let mut workspace = Workspace::with_profile(profile.join("library"), profile.join("pdf"))?;"""
    assert source.count(local) == 1
    source = source.replace(local, isolated)
    if discovery_feed is not None:
        name = "didakt-pdf-discovery-fixture"
        source = with_offline_browse(source)
        (directory / "discovery.xml").write_text(discovery_feed)

    (directory / "main.rs").write_text(source)
    (directory / "Cargo.toml").write_text(f"""
[package]
name = "{name}"
version = "0.0.0"
edition = "2024"

[[bin]]
name = "{name}"
path = "main.rs"

[dependencies]
didakt = {{ path = {json.dumps(str(source_root))}, features = {json.dumps(features)} }}
crossterm = "0.29"
ratatui = {{ version = "0.30.2", default-features = false, features = ["crossterm_0_29"] }}
signal-hook = {{ version = "0.3", default-features = false }}
zeroize = "1"
""")
    shutil.copyfile(source_root / "Cargo.lock", directory / "Cargo.lock")
    if target is None:
        target = Path(os.environ.get("CARGO_TARGET_DIR", source_root / "target")).resolve()
    subprocess.run(
        ["cargo", "build", "--release", "--offline", "--manifest-path", str(directory / "Cargo.toml"),
         "--target-dir", str(target)],
        check=True,
    )
    return target / "release" / name


def with_offline_browse(source):
    # Replace just the Browse completion. Inbox and revision polling still use
    # the shared client, which the native smoke runs inside a network sandbox.
    start = source.index("fn update_discovery(")
    end = source.index("\n}\n", start) + len("\n}\n")
    fixture = """fn update_discovery(workspace: &mut Workspace, _client: &Client) -> bool {
    use didakt::arxiv::parse_feed;
    use didakt::discovery::{Completion, DiscoveryError, FeedResults};

    workspace.take_discovery_update().is_some_and(|request| {
        let result = parse_feed(include_str!("discovery.xml"))
            .map(FeedResults::Papers)
            .map_err(|error| DiscoveryError::Failed(error.to_string()));

        workspace.finish_discovery(Completion {
            generation: request.generation,
            result,
        })
    })
}
"""

    return source[:start] + fixture + source[end:]


def create_profile(directory, page=1, source="graphics-pages.pdf", scroll_row=0):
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
        "position": {"page": page, "pdf_scroll_row": scroll_row},
    }))
    shutil.copyfile(ROOT / "tests/fixtures" / source, directory / "pdf" / f"{PAPER_ID}.pdf")
    return record


def graphics(data, frame_end=FRAME_END):
    chunks = []
    for command in KITTY_COMMAND.finditer(data):
        fields = dict(item.split(b"=", 1) for item in command[1].split(b",") if b"=" in item)
        if fields.get(b"a") in (b"T", b"t") and b"f" in fields:
            header = fields
            chunks = [command[2]]
        elif chunks and b"m" in fields:
            chunks.append(command[2])

        if chunks and fields.get(b"m") == b"0" and frame_end in data[command.end():]:
            pixels = b"".join(base64.b64decode(chunk) for chunk in chunks)
            if header.get(b"o") == b"z":
                pixels = zlib.decompress(pixels)

            assert len(pixels) == int(header[b"s"]) * int(header[b"v"]) * 4
            yield header, pixels
            chunks = []


def graphic(data, frame_end=FRAME_END):
    image = next(graphics(data, frame_end), None)
    return image[1] if image else None


class Terminal:
    def __init__(self, fd, pid):
        self.fd = fd
        self.pid = pid

    def send(self, keys):
        os.write(self.fd, keys)

    def resize(self, rows, columns):
        termios.tcsetwinsize(self.fd, (rows, columns))
        # The runner reads from a PTY slave but does not own its controlling terminal.
        os.kill(self.pid, signal.SIGWINCH)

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

    def wait_frame(self, match):
        # A read can end halfway through a redraw, after an earlier frame's terminator.
        start = 0
        matched = None

        def complete_frame(data):
            nonlocal start, matched
            while (end := data.find(FRAME_END, start)) >= 0:
                end += len(FRAME_END)
                frame = bytes(data[start:end])
                start = end

                if match(frame):
                    matched = frame
                    return True

            return False

        self.wait(complete_frame)
        return matched

    def reader_frame(self):
        def has_reader_upload(frame):
            return any(int(header[b"c"]) >= MIN_READER_COLUMNS for header, _ in graphics(frame))

        return self.wait_frame(has_reader_upload)

    def image(self):
        return graphic(self.reader_frame())

    def quit(self):
        self.send(b"q")
        self.wait(LEAVE_SCREEN)


def terminal_environment(term):
    environment = os.environ.copy()
    for name in (
        "HERDR_PANE_ID", "KONSOLE_VERSION", "NO_COLOR", "TMUX", "TMUX_PANE", "WEZTERM_EXECUTABLE",
    ):
        environment.pop(name, None)
    environment.update(TERM=term, TERM_PROGRAM="didakt-pty")
    return environment


@contextmanager
def launch(binary, profile, rows=17, columns=108, herdr=False, shim=None, reply=KITTY_REPLY):
    environment = terminal_environment("xterm-kitty")
    if herdr:
        environment.update(HERDR_PANE_ID="test:p1", TERM="xterm-256color", TERM_PROGRAM="herdr")
    if shim:
        environment["PATH"] = f"{shim}{os.pathsep}{environment['PATH']}"

    with run_in_pty([binary, profile], environment, rows, columns) as (terminal, process):
        terminal.wait(PROBE)
        terminal.send(reply)

        # Short sidebars can scroll Browse out of view. Saved papers starts selected.
        start = terminal.wait(lambda data: b"Saved papers" in data and FRAME_END in data)
        assert PROBE not in start

        # The sidebar can appear before the library finishes loading. Enter
        # only opens the selected paper once its footer action is available.
        terminal.send(FOCUS_PDF)
        terminal.wait_frame(lambda frame: b"Open" in frame or b"Resume" in frame)
        terminal.send(b"\r")

        yield terminal
        assert process.wait(timeout=TIMEOUT) == 0


@contextmanager
def run_in_pty(command, environment, rows, columns, *, own_process_group=False):
    master, slave = pty.openpty()
    try:
        termios.tcsetwinsize(slave, (rows, columns))
        with subprocess.Popen(
            command, stdin=slave, stdout=slave, stderr=slave, env=environment,
            start_new_session=own_process_group,
        ) as process:
            try:
                yield Terminal(master, process.pid), process
            finally:
                if own_process_group:
                    stop_pty_process_group(process)
                elif process.poll() is None:
                    process.kill()
    finally:
        os.close(master)
        os.close(slave)


def stop_pty_process_group(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=PTY_SHUTDOWN_GRACE_SECONDS)
        except subprocess.TimeoutExpired:
            pass

    # An interrupted fixture may still own a raster child after the app exits.
    try:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except PermissionError:
            # On macOS a forked renderer can still be completing exec after its parent exits.
            time.sleep(PTY_GROUP_RETRY_SECONDS)
            os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass

    process.wait(timeout=TIMEOUT)


def wrap_mutool(shim, script):
    # The final argument to mutool draw selects the physical page.
    wrapper = shim / "mutool"
    wrapper.write_text(
        "#!/bin/sh\n"
        f"mutool={shlex.quote(shutil.which('mutool'))}\n"
        'if [ "$1 $2 $3 $4" != "draw -q -F pnm" ]; then\n'
        '  exec "$mutool" "$@"\n'
        'fi\n'
        "for argument in \"$@\"; do\n"
        "  page=$argument\n"
        "done\n"
        + script
    )
    wrapper.chmod(0o755)


def test_missing_mutool_offers_retry(binary, profile):
    create_profile(profile, page=2)
    tools = profile / "tools"
    tools.mkdir()

    with patch.dict(os.environ, PATH=str(tools)):
        with launch(binary, profile) as terminal:
            failure = terminal.wait(lambda data: b"Retry" in data and FRAME_END in data)
            assert b"mutool" in failure
            terminal.quit()


def test_retry(binary, profile):
    create_profile(profile, page=2)
    shim = profile / "shim"
    shim.mkdir()
    fail = shim / "fail-once"
    fail.touch()

    wrap_mutool(
        shim,
        f"if [ -e {shlex.quote(str(fail))} ]; then\n"
        f"  rm -- {shlex.quote(str(fail))}\n"
        "  exit 29\n"
        "fi\n"
        'exec "$mutool" "$@"\n',
    )

    with launch(binary, profile, rows=8, columns=50, shim=shim) as terminal:
        # The Retry keycap and label have separate ANSI styles.
        terminal.wait(lambda data: b"Retry" in data and FRAME_END in data)

        terminal.send(b"r")
        retried = terminal.wait(graphic)
        assert b"Opening PDF" not in retried

        terminal.quit()


def kitty_row(row):
    return KITTY_PLACEHOLDER + (KITTY_COORDINATES[row] + KITTY_COORDINATES[0]).encode()


def starts_at_row(frame, row):
    return frame.startswith(kitty_row(row), frame.index(KITTY_PLACEHOLDER))


def viewport_frame(data):
    return data.count(KITTY_PLACEHOLDER) > 20 and FRAME_END in data


def test_resume(binary, profile):
    record = create_profile(profile)
    with launch(binary, profile) as terminal:
        original = terminal.image()
        for row in range(1, SCROLL_STEPS + 1):
            terminal.send(DOWN)
            frame = terminal.wait_frame(viewport_frame)
            assert starts_at_row(frame, row)
            assert graphic(frame) is None, "A warm scroll uploaded a replacement image"
        terminal.send(b"s")
        terminal.wait(FRAME_END)
        terminal.quit()

    position = json.loads(record.read_text())["position"]
    assert position["pdf_scroll_row"] == SCROLL_STEPS, position
    assert position["pdf_scroll_page_rows"] > SCROLL_STEPS

    with launch(binary, profile) as terminal:
        frame = terminal.reader_frame()
        assert starts_at_row(frame, SCROLL_STEPS)
        assert graphic(frame) == original
        terminal.quit()


def test_zoom_pan_and_resume_use_the_same_physical_page(binary, profile):
    record = create_profile(profile, source="continuous-pages.pdf", scroll_row=SCROLL_STEPS)

    with launch(binary, profile) as terminal:
        original, _ = next(graphics(terminal.reader_frame()))
        pane_columns = int(original[b"c"])
        original_rows = int(original[b"r"])

        terminal.send(b"+")
        zoomed, _ = next(graphics(terminal.reader_frame()))
        page_columns = int(zoomed[b"c"])
        page_rows = int(zoomed[b"r"])
        assert page_columns == round(pane_columns * 1.2)

        # The old profile only stored a row. Zoom must anchor that row before
        # changing the grid. Both pan directions keep the uploaded image.
        source_row = SCROLL_STEPS * page_rows // original_rows
        right_edge = page_columns - pane_columns
        right_origin = KITTY_PLACEHOLDER + (
            KITTY_COORDINATES[source_row] + KITTY_COORDINATES[right_edge]
        ).encode()

        terminal.send(b"]" * right_edge)
        right = terminal.wait_frame(lambda frame: right_origin in frame and viewport_frame(frame))
        assert graphic(right) is None

        terminal.send(b"[" * right_edge)
        left = terminal.wait_frame(lambda frame: kitty_row(source_row) in frame and viewport_frame(frame))
        assert graphic(left) is None

        # SGR mouse reports for a horizontal drag on the zoomed page.
        press_left = b"\x1b[<0;50;10M"
        drag_left = b"\x1b[<32;46;10M"
        release_left = b"\x1b[<0;46;10m"
        terminal.send(press_left + drag_left + release_left)

        dragged_columns = 4
        origin = KITTY_COORDINATES[source_row] + KITTY_COORDINATES[dragged_columns]
        dragged = KITTY_PLACEHOLDER + origin.encode()
        terminal.wait_frame(lambda frame: dragged in frame and viewport_frame(frame))

        terminal.send(b"s")
        terminal.wait(FRAME_END)
        terminal.quit()

    position = json.loads(record.read_text())["position"]
    assert position == {
        "page": 1,
        "pdf_scroll_row": SCROLL_STEPS,
        "pdf_scroll_page_rows": original_rows,
    }

    with launch(binary, profile) as terminal:
        frame = terminal.reader_frame()
        assert starts_at_row(frame, SCROLL_STEPS)
        restored, _ = next(graphics(frame))
        assert int(restored[b"c"]) == pane_columns
        terminal.quit()


def test_trackpad_pans_both_axes_without_changing_zoom(binary, profile):
    create_profile(profile, source="continuous-pages.pdf")

    with launch(binary, profile, rows=28, columns=120) as terminal:
        def expect_origin(row, column):
            coordinates = KITTY_COORDINATES[row] + KITTY_COORDINATES[column]
            origin = KITTY_PLACEHOLDER + coordinates.encode()
            frame = terminal.wait_frame(
                lambda data: viewport_frame(data) and data.startswith(origin, data.index(KITTY_PLACEHOLDER))
            )
            assert graphic(frame) is None

        fitted, _ = next(graphics(terminal.reader_frame()))
        terminal.send(WHEEL_RIGHT_PAPER + WHEEL_DOWN_PAPER)
        expect_origin(1, 0)

        terminal.send(UP)
        expect_origin(0, 0)

        terminal.send(b"+")
        zoomed, _ = next(graphics(terminal.reader_frame()))
        right_edge = int(zoomed[b"c"]) - int(fitted[b"c"])
        assert right_edge > PAN_STEP_COLUMNS

        # Reach the edge, then reverse on both axes within one swipe.
        terminal.send(WHEEL_RIGHT_PAPER * right_edge + WHEEL_DOWN_PAPER)
        expect_origin(1, right_edge)

        terminal.send(WHEEL_RIGHT_PAPER + WHEEL_UP_PAPER + WHEEL_LEFT_PAPER + WHEEL_DOWN_PAPER * 2)
        expect_origin(2, right_edge - PAN_STEP_COLUMNS)

        # A sideways tick over the sidebar must leave the PDF at its left edge.
        terminal.send(WHEEL_LEFT_PAPER * right_edge + WHEEL_RIGHT_SIDEBAR + WHEEL_UP_PAPER)
        expect_origin(1, 0)

        terminal.send(FOCUS_CHAT)
        terminal.wait(FRAME_END)
        terminal.send(WHEEL_RIGHT_PAPER)
        expect_origin(1, PAN_STEP_COLUMNS)

        # Typing still reaches the composer after scrolling over the PDF.
        terminal.send(b"Z")
        terminal.wait(b"Z")
        terminal.send(BACKSPACE)

        terminal.send(WHEEL_LEFT_PAPER + CTRL_WHEEL_UP_PAPER)
        enlarged, _ = next(graphics(terminal.reader_frame()))
        assert int(enlarged[b"c"]) > int(zoomed[b"c"])

        terminal.send(FOCUS_PDF)
        terminal.wait(FRAME_END)
        terminal.quit()


def test_zoom_reversal_keeps_the_original_row_on_reopen(binary, profile):
    record = create_profile(profile, source="continuous-pages.pdf", scroll_row=SCROLL_STEPS)
    with launch(binary, profile) as terminal:
        original, pixels = next(graphics(terminal.reader_frame()))
        original_rows = int(original[b"r"])

        terminal.send(b"+")
        zoomed, _ = next(graphics(terminal.reader_frame()))
        zoomed_row = SCROLL_STEPS * int(zoomed[b"r"]) // original_rows

        terminal.send(DOWN)
        down = terminal.wait_frame(viewport_frame)
        assert starts_at_row(down, zoomed_row + 1)

        terminal.send(WHEEL_UP_PAPER)
        up = terminal.wait_frame(viewport_frame)
        assert starts_at_row(up, zoomed_row)
        terminal.quit()

    position = json.loads(record.read_text())["position"]
    assert position["pdf_scroll_row"] == SCROLL_STEPS, position
    assert position["pdf_scroll_page_rows"] == original_rows, position

    with launch(binary, profile) as terminal:
        frame = terminal.reader_frame()
        assert starts_at_row(frame, SCROLL_STEPS)
        assert graphic(frame) == pixels
        terminal.quit()


def test_resume_tracks_the_presented_page_during_a_pending_turn(binary, profile):
    record = create_profile(profile, page=2, source="continuous-pages.pdf")
    shim = profile / "shim"
    shim.mkdir()
    pending = shim / "page-three-started"

    wrap_mutool(
        shim,
        'if [ "$page" = 3 ]; then\n'
        f"  touch {shlex.quote(str(pending))}\n"
        f"  exec sleep {2 * TIMEOUT}\n"
        "fi\n"
        'exec "$mutool" "$@"\n',
    )

    for save_pending in (True, False):
        with launch(binary, profile, shim=shim) as terminal:
            page_two = terminal.image()
            terminal.send(RIGHT)

            deadline = time.monotonic() + TIMEOUT
            while not pending.exists():
                assert time.monotonic() < deadline, "Page 3 raster never started"
                time.sleep(0.01)

            if save_pending:
                terminal.send(b"s")
            terminal.quit()

        position = json.loads(record.read_text())["position"]
        assert position["page"] == 2, (save_pending, position)
        pending.unlink()

    with launch(binary, profile) as terminal:
        assert terminal.image() == page_two
        terminal.send(RIGHT)
        page_three = terminal.image()
        assert page_three != page_two
        terminal.quit()

    assert json.loads(record.read_text())["position"]["page"] == 3

    with launch(binary, profile) as terminal:
        assert terminal.image() == page_three
        terminal.quit()


def test_question_capture_keeps_the_presented_page_during_a_pending_turn(binary, profile):
    shown_page = 2
    requested_page = 3
    create_profile(profile, page=shown_page, source="continuous-pages.pdf")
    shim = profile / "shim"
    shim.mkdir()
    pending = shim / "page-started"
    release = shim / "release-page"
    finished = shim / "page-finished"

    wrap_mutool(
        shim,
        f'if [ "$page" != {requested_page} ]; then\n'
        '  exec "$mutool" "$@"\n'
        "fi\n"
        f"touch {shlex.quote(str(pending))}\n"
        f"while [ ! -e {shlex.quote(str(release))} ]; do sleep 0.01; done\n"
        '"$mutool" "$@" || exit $?\n'
        f"touch {shlex.quote(str(finished))}\n",
    )

    def wait_for_file(file):
        deadline = time.monotonic() + TIMEOUT
        while not file.exists():
            assert time.monotonic() < deadline, f"Expected {file.name}"
            time.sleep(0.01)

    state = profile / "library" / "workspace" / "research.json"
    question = "Did the evidence survive a pending page turn?"
    with launch(binary, profile, shim=shim) as terminal:
        try:
            terminal.image()
            terminal.send(RIGHT)
            wait_for_file(pending)

            terminal.send(b"a")
            terminal.wait(b"Capture project question")
            terminal.send(DOWN + DOWN + b"\r")
            terminal.wait(b"Choose project")
            terminal.send(b"\r")
            terminal.wait(b"Continue")
            terminal.send(b"Held-raster project\r")
            form = terminal.wait(lambda data: PAPER_ID.encode() in data and b"p." in data)
            assert f"p.{shown_page}".encode() in form, form
        finally:
            release.touch()

        wait_for_file(finished)
        terminal.send(b"\x1b[200~" + question.encode() + b"\x1b[201~")
        terminal.wait(question.encode())
        terminal.send(b"\t")
        terminal.wait(lambda data: FRAME_END in data)
        terminal.send(b"\r")
        wait_for_file(state)
        terminal.wait(b"Actions")
        terminal.quit()

    projects = json.loads(state.read_text())["projects"]
    assert len(projects) == 1
    saved, = projects[0]["questions"]
    assert saved["text"] == question
    assert saved["origin"]["page"] == shown_page


def test_native_seam_contains_both_image_only_pages(binary, profile):
    # A 108-column compact paper pane fits page 1 into 83 rows at this font size.
    create_profile(profile, source="continuous-pages.pdf", scroll_row=SEAM_ROW)
    with launch(binary, profile) as terminal:
        frame = terminal.reader_frame()
        (_, red), (_, green) = graphics(frame)
        assert kitty_row(SEAM_ROW) in frame and kitty_row(0) in frame

        red_middle = len(red) // 8 * 4
        green_middle = len(green) // 8 * 4
        assert red[red_middle] > red[red_middle + 1]
        assert green[green_middle + 1] > green[green_middle]

        # Check individual rows at a deliberate pace, below the rapid swipe threshold.
        slow_tick_seconds = 0.06
        # The last forward step reaches row zero of page two.
        forward_rows = [*range(SEAM_ROW + 1, FIRST_PAGE_ROWS), 0]
        for down, up in ((b"j", b"k"), (WHEEL_DOWN_PAPER, WHEEL_UP_PAPER)):
            for row in forward_rows:
                time.sleep(slow_tick_seconds)
                terminal.send(down)
                moved = terminal.wait_frame(viewport_frame)
                assert starts_at_row(moved, row)
                assert graphic(moved) is None, "Forward scroll should reuse uploaded pages"

            for row in range(FIRST_PAGE_ROWS - 1, SEAM_ROW - 1, -1):
                time.sleep(slow_tick_seconds)
                terminal.send(up)
                moved = terminal.wait_frame(viewport_frame)
                assert starts_at_row(moved, row)
                assert kitty_row(0) in moved, "Reverse scroll should show both pages at the seam"
                assert graphic(moved) is None, "Reverse scroll should reuse uploaded pages"

        terminal.quit()


def test_queued_wheel_reports_do_not_gain_speed_while_draining(binary, profile):
    record = create_profile(profile, source="continuous-pages.pdf")
    with launch(binary, profile) as terminal:
        terminal.image()

        # One write simulates a backlog after a slow frame. Save must see the
        # exact distance, even when the loop needs multiple frames to catch up.
        down_ticks = 36
        up_ticks = 16
        terminal.send(WHEEL_DOWN_PAPER * down_ticks + WHEEL_UP_PAPER * up_ticks + b"s")
        terminal.wait(FRAME_END)
        terminal.quit()

    position = json.loads(record.read_text())["position"]
    assert position["pdf_scroll_row"] == down_ticks - up_ticks, position


def test_wheel_burst_reverses_across_the_seam_before_the_next_key(binary, profile):
    start = FIRST_PAGE_ROWS - 2
    record = create_profile(profile, source="continuous-pages.pdf", scroll_row=start)
    with launch(binary, profile) as terminal:
        assert len(list(graphics(terminal.reader_frame()))) == 2

        # Cross onto page two, return to page one, then move down one row by keyboard.
        terminal.send(WHEEL_DOWN_PAPER * 3 + WHEEL_UP_PAPER * 3 + DOWN)
        moved = terminal.wait_frame(lambda frame: viewport_frame(frame) and starts_at_row(frame, start + 1))
        assert kitty_row(0) in moved
        assert graphic(moved) is None

        terminal.send(b"s")
        terminal.wait(FRAME_END)
        terminal.quit()

    position = json.loads(record.read_text())["position"]
    assert position["page"] == 1, position
    assert position["pdf_scroll_row"] == start + 1, position


def test_wheel_advances_and_reverses_the_original_page(binary, profile):
    create_profile(profile, source="continuous-pages.pdf")
    with launch(binary, profile) as terminal:
        terminal.image()
        terminal.send(WHEEL_DOWN_PAPER)
        moved = terminal.wait(lambda data: kitty_row(1) in data and viewport_frame(data))
        assert graphic(moved) is None

        terminal.send(WHEEL_UP_PAPER)
        restored = terminal.wait(lambda data: kitty_row(0) in data and viewport_frame(data))
        assert graphic(restored) is None
        terminal.quit()


def test_rapid_reader_ticks_move_one_row_each_even_with_pointer_drift(binary, profile):
    record = create_profile(profile, source="continuous-pages.pdf")
    with launch(binary, profile) as terminal:
        terminal.image()

        def first_viewport(data):
            # A one-cell repaint can share a PTY read with the next scroll frame.
            for body in data.split(FRAME_END)[:-1]:
                frame = body + FRAME_END
                if viewport_frame(frame):
                    return frame

            return None

        def step(report, expected_row):
            # Wait for each frame so the next tick arrives individually, outside a batch.
            terminal.send(report)
            output = terminal.wait(first_viewport)
            frame = first_viewport(output)
            first_pixel = frame.index(KITTY_PLACEHOLDER)
            assert frame.startswith(kitty_row(expected_row), first_pixel), expected_row
            assert graphic(output) is None

        for row in range(1, SCROLL_STEPS + 1):
            step(WHEEL_DOWN_PAPER, row)

        step(WHEEL_UP_PAPER, SCROLL_STEPS - 1)

        pointer_move = b"\x1b[<35;51;10M"
        shifted_down = b"\x1b[<65;51;10M"
        step(pointer_move + shifted_down, SCROLL_STEPS)
        step(UP, SCROLL_STEPS - 1)

        terminal.send(b"s")
        terminal.wait(FRAME_END)
        terminal.quit()

    position = json.loads(record.read_text())["position"]
    assert position["pdf_scroll_row"] == SCROLL_STEPS - 1, position


def test_reader_wheel_chain_clamps_at_the_top_before_reversing(binary, profile):
    record = create_profile(profile, source="continuous-pages.pdf")
    with launch(binary, profile) as terminal:
        terminal.image()

        # The extra upward steps stop at the top and must not cancel the next swipe.
        move_right = b"\x1b[<35;51;10M"
        shifted_up = b"\x1b[<64;51;10M"
        move_left = b"\x1b[<35;50;10M"
        swipe = (
            WHEEL_DOWN_PAPER * SCROLL_STEPS
            + move_right
            + shifted_up * (SCROLL_STEPS + 2)
            + move_left
            + WHEEL_DOWN_PAPER
        )
        terminal.send(swipe + DOWN + b"s")
        terminal.wait(lambda data: kitty_row(2) in data and viewport_frame(data))
        terminal.quit()

    position = json.loads(record.read_text())["position"]
    assert position["pdf_scroll_row"] == 2, position


def test_help_does_not_retire_or_reupload_displayed_pages(binary, profile):
    create_profile(profile, source="continuous-pages.pdf")
    with launch(binary, profile, rows=50, columns=160) as terminal:
        terminal.image()
        terminal.send(b"\x18z")
        terminal.image()

        terminal.send(b"\x18?")
        overlay = terminal.wait(lambda data: b"Keybindings" in data and FRAME_END in data)
        assert b"a=d" not in overlay
        assert graphic(overlay) is None

        terminal.send(b"\x1b")
        restored = terminal.wait(viewport_frame)
        assert graphic(restored) is None
        terminal.quit()


def test_herdr_uses_kitty_without_opt_in(binary, profile):
    create_profile(profile, page=2)
    with launch(binary, profile, herdr=True, reply=KITTY_WITHOUT_CELL_SIZE) as terminal:
        opened = terminal.wait(herdr_placement_frame)
        pixels = graphic(opened)
        green = sum(g > r and g > b for r, g, b, _ in zip(*[iter(pixels)] * 4))
        assert green > 100, "Expected the landscape figure's green pixels"
        terminal.quit()


def herdr_placement_frame(data):
    place = data.find(b"\x1b_Ga=p,")
    return place >= 0 and data.find(FRAME_END, place) >= 0


def herdr_placements(data):
    return [
        dict(field.split(b"=") for field in command[1].split(b","))
        for command in KITTY_COMMAND.finditer(data)
        if command[1].startswith(b"a=p,")
    ]


def test_herdr_scroll_repositions_retained_page(binary, profile):
    create_profile(profile, source="continuous-pages.pdf")
    with launch(binary, profile, herdr=True) as terminal:
        opened = terminal.wait(herdr_placement_frame)
        assert graphic(opened) is not None
        placements = herdr_placements(opened)
        assert len(placements) == 1, "Herdr should get one cropped placement for the visible page"
        image_id = placements[0][b"i"]

        terminal.send(DOWN)
        scrolled = terminal.wait(herdr_placement_frame)
        moved = herdr_placements(scrolled)
        assert len(moved) == 1
        assert moved[0][b"i"] == image_id
        assert int(moved[0][b"y"]) > 0
        assert graphic(scrolled) is None, "A warm scroll retransmitted the page"
        terminal.quit()


def test_herdr_seam_separates_retained_placements(binary, profile):
    create_profile(profile, source="continuous-pages.pdf", scroll_row=SEAM_ROW)

    def seam_frame(data):
        last_placement = data.rfind(b"\x1b_Ga=p,")
        if last_placement < 0 or data.rfind(FRAME_END) <= last_placement:
            return False

        return len(herdr_placements(data)) == 2

    def lower_placement_row(frame):
        # Each retained placement starts at the cursor position emitted just before it.
        rows = re.findall(rb"\x1b\[(\d+);\d+H(?=\x1b_Ga=p,)", frame)
        upper, lower = map(int, rows)
        upper_height = int(herdr_placements(frame)[0][b"r"])
        assert lower - upper - upper_height == 1
        return lower

    with launch(binary, profile, herdr=True) as terminal:
        opened = terminal.wait(seam_frame)
        opening_row = lower_placement_row(opened)
        image_ids = [placement[b"i"] for placement in herdr_placements(opened)]

        for move, expected_row in ((DOWN, opening_row - 1), (UP, opening_row)):
            terminal.send(move)
            scrolled = terminal.wait(seam_frame)
            assert lower_placement_row(scrolled) == expected_row
            assert [placement[b"i"] for placement in herdr_placements(scrolled)] == image_ids
            assert graphic(scrolled) is None, "A warm seam scroll retransmitted a page"

        terminal.quit()


def test_herdr_dialog_restores_the_native_placement(binary, profile):
    create_profile(profile)
    with launch(binary, profile, rows=45, columns=154, herdr=True) as terminal:
        opened = terminal.wait(herdr_placement_frame)
        (placement,) = herdr_placements(opened)
        hide = b"a=d,i=" + placement[b"i"] + b",p=" + placement[b"p"] + b",q=2,d=i;"

        terminal.send(b"\x18?")
        help_frame = terminal.wait(
            lambda data: b"Keybindings" in data and hide in data and FRAME_END in data,
        )
        assert "▀".encode() in opened
        assert graphic(help_frame) is None

        terminal.send(b"\x1b")
        restored = terminal.wait(herdr_placement_frame)
        assert placement in herdr_placements(restored)
        assert graphic(restored) is None, "Closing Help should reuse the retained page"
        terminal.quit()


def test_hidpi_reader_uploads_the_full_cell_grid_after_zoom(binary, profile):
    create_profile(profile, source="continuous-pages.pdf")
    cell_width, cell_height = 18, 40
    reply = KITTY_REPLY.replace(b"6;24;14t", f"6;{cell_height};{cell_width}t".encode())

    # A late Saved papers thumbnail can arrive after the reader opens.
    min_reader_columns = 20
    previous_edge_limit = 1600

    def reader_upload(data):
        for header, _ in graphics(data):
            if int(header[b"c"]) >= min_reader_columns:
                return header

        return None

    def read_grid(terminal):
        header = reader_upload(terminal.wait(reader_upload))
        columns = int(header[b"c"])
        rows = int(header[b"r"])

        assert rows * cell_height > previous_edge_limit
        assert int(header[b"s"]) == columns * cell_width
        assert int(header[b"v"]) == rows * cell_height

        return columns, rows

    with launch(binary, profile, columns=86, reply=reply) as terminal:
        columns, rows = read_grid(terminal)

        terminal.send(b"+")
        zoomed_columns, zoomed_rows = read_grid(terminal)

        assert zoomed_columns > columns
        assert zoomed_rows > rows
        terminal.quit()


def test_herdr_resize_replays_placement_after_clear(binary, profile):
    create_profile(profile, page=2)
    with launch(binary, profile, herdr=True, rows=40) as terminal:
        opened = terminal.wait(herdr_placement_frame)
        (placement,) = herdr_placements(opened)

        terminal.resize(rows=41, columns=108)
        resized = terminal.wait(herdr_placement_frame)
        (restored,) = herdr_placements(resized)
        assert placement == restored, "The resize should keep the same page geometry"
        assert graphic(resized) == graphic(opened), "The clear must replay the original page pixels"
        terminal.quit()


def test_text_extraction_failure_keeps_the_raster_reader(binary, profile):
    record = create_profile(profile)
    shim = profile / "shim"
    shim.mkdir()
    attempted = shim / "text-attempted"
    wrapper = shim / "mutool"
    wrapper.write_text(
        "#!/bin/sh\n"
        'if [ "$1 $2 $3 $4" = "draw -q -F txt" ]; then\n'
        f"  touch {shlex.quote(str(attempted))}\n"
        "  exit 29\n"
        "fi\n"
        f"exec {shlex.quote(shutil.which('mutool'))} \"$@\"\n"
    )
    wrapper.chmod(0o755)

    with launch(binary, profile, shim=shim) as terminal:
        first_page = terminal.image()

        terminal.send(b"\t\x05")  # Focus chat and explain the current page.
        terminal.wait(b"Evidence limit")
        assert attempted.exists()
        assert not (profile / "pdf" / f"{PAPER_ID}.text.json").exists()

        terminal.send(FOCUS_PDF + RIGHT)
        assert terminal.image() != first_page
        terminal.quit()

    assert json.loads(record.read_text())["position"]["page"] == 2


def test_tmux_passthrough(binary, profile):
    create_profile(profile)
    config = profile / "tmux.conf"
    config.write_text(
        'set-option -g allow-passthrough all\nset-option -g terminal-features "xterm*:RGB"\n'
    )
    environment = terminal_environment("xterm-256color")

    for inherited, setting in ((True, "all"), (False, "off")):
        base = ["tmux", "-L", f"didakt-pdf-pty-{os.getpid()}-{setting}", "-f", str(config)]
        command = shlex.join([str(binary), str(profile)])
        command += '; printf "\nDIDAKT_EXIT=%s\n" "$?"; IFS= read -r unused'
        if not inherited:
            command = 'tmux set-option -p -t "$TMUX_PANE" allow-passthrough off; ' + command

        # Do not start Didakt's one-shot capability query before the tmux client attaches.
        command = 'printf "PTY attached\n"; IFS= read -r start; ' + command

        try:
            with run_in_pty([*base, "new-session", "-s", "graphics", command],
                            environment, rows=20, columns=108) as (terminal, process):
                terminal.wait(b"PTY attached")
                terminal.send(b"\r")
                if inherited:
                    terminal.wait(PROBE)
                    terminal.send(KITTY_REPLY)

                start = terminal.wait(b"Saved papers")
                assert PROBE not in start
                assert_tmux_passthrough(base, setting, inherited)

                terminal.send(FOCUS_PDF + b"\r")
                if inherited:
                    terminal.wait(lambda data: graphic(data, frame_end=KITTY_PLACEHOLDER))
                else:
                    fallback = terminal.wait("▀".encode())
                    assert graphic(fallback) is None

                terminal.send(b"q")
                terminal.wait(b"DIDAKT_EXIT=0")
                assert_tmux_passthrough(base, setting, inherited)

                terminal.send(b"\r")
                terminal.wait(b"[exited]")
                assert process.wait(timeout=TIMEOUT) == 0
        finally:
            subprocess.run([*base, "kill-server"], capture_output=True)


@contextmanager
def ghostty_tmux_session(binary, profile, extra_path=None):
    base = ["tmux", "-L", f"didakt-ghostty-{os.getpid()}", "-f", "/dev/null"]
    environment = terminal_environment("xterm-ghostty")
    environment["TERM_PROGRAM"] = "ghostty"
    if extra_path is not None:
        environment["PATH"] = f"{extra_path}{os.pathsep}{environment['PATH']}"

    pid_file = profile / "pid"
    record_pid = f"echo $$ > {shlex.quote(str(pid_file))}"
    app = shlex.join([str(binary), str(profile)])
    run_didakt = shlex.join(["sh", "-c", f"{record_pid}; exec {app}"])
    command = f"echo READY; read start; {run_didakt}; echo DIDAKT_EXIT=$?; read end"

    try:
        with run_in_pty([*base, "new-session", "-s", "graphics", command],
                        environment, rows=20, columns=108) as (terminal, _):
            terminal.wait(b"READY")
            yield terminal, base, pid_file
    finally:
        subprocess.run([*base, "kill-server"], capture_output=True)


def assert_default_tmux_global_option(base):
    value = subprocess.check_output(
        [*base, "show-options", "-gv", "allow-passthrough"], text=True, timeout=TIMEOUT,
    )
    assert value.strip() == "off"


def test_ghostty_tmux_forwards_the_direct_page_raster(binary, profile):
    create_profile(profile, source="physical-pages.pdf")
    # The default tmux status bar occupies one terminal row.
    with launch(binary, profile, rows=19, columns=108) as direct:
        direct_page = direct.image()
        direct.quit()

    with ghostty_tmux_session(binary, profile) as (terminal, base, _):
        assert_default_tmux_global_option(base)
        assert_tmux_passthrough(base, "off", inherited=True)
        terminal.send(b"\r")

        startup = terminal.wait(lambda data: PROBE in data or b"Saved papers" in data)
        assert PROBE in startup, "Default Ghostty/tmux startup skipped the graphics probe"
        terminal.send(KITTY_REPLY)
        terminal.wait(b"Saved papers")
        terminal.send(FOCUS_PDF + b"\r")

        frame = terminal.wait(lambda data: graphic(data, frame_end=KITTY_PLACEHOLDER))
        assert graphic(frame, frame_end=KITTY_PLACEHOLDER) == direct_page
        assert_tmux_passthrough(base, "all", inherited=False)
        assert_default_tmux_global_option(base)

        terminal.send(b"q")
        terminal.wait(b"DIDAKT_EXIT=0")
        assert_tmux_passthrough(base, "off", inherited=True)
        assert_default_tmux_global_option(base)


def tmux_discard_counter(profile):
    counter = profile / "discarded-bytes"
    counter.write_text("0\n")
    shim = profile / "shim"
    shim.mkdir()
    tmux = shlex.quote(shutil.which("tmux"))
    counter_path = shlex.quote(str(counter))

    # Keep the real tmux transport and make its discard report deterministic.
    wrapper = shim / "tmux"
    wrapper.write_text(
        "#!/bin/sh\n"
        "case \"$*\" in\n"
        "  *client_discarded*)\n"
        f"    {tmux} \"$@\" | awk -v discarded=\"$(cat {counter_path})\" "
        "'NF == 4 { $4 = discarded } { print }'\n"
        "    ;;\n"
        f"  *) exec {tmux} \"$@\" ;;\n"
        "esac\n"
    )
    wrapper.chmod(0o755)

    return counter, shim


def test_ghostty_tmux_replays_the_same_raster_after_output_is_discarded(binary, profile):
    create_profile(profile, source="physical-pages.pdf")
    counter, shim = tmux_discard_counter(profile)

    with ghostty_tmux_session(binary, profile, extra_path=shim) as (terminal, base, _):
        terminal.send(b"\r")
        terminal.wait(PROBE)
        terminal.send(KITTY_REPLY)
        terminal.wait(lambda data: b"Saved papers" in data and FRAME_END in data)
        terminal.send(FOCUS_PDF + b"\r")

        initial = next(graphics(terminal.wait(graphic)))
        counter.write_text("1\n")
        # The original frame terminator can be lost with the image.
        recovery_frame = terminal.wait(graphic)
        replay = next(graphics(recovery_frame))
        assert replay == initial

        finalizer, upload = list(KITTY_COMMAND.finditer(recovery_frame))[:2]
        assert b"m=0" in finalizer[1] and b"q=2" in finalizer[1]
        assert not finalizer[2]
        assert b"a=T" in upload[1]

        terminal.send(b"q")
        terminal.wait(b"DIDAKT_EXIT=0")
        assert_tmux_passthrough(base, "off", inherited=True)
        assert_default_tmux_global_option(base)


def test_ghostty_tmux_retains_the_previous_view_until_a_seam_upload_settles(binary, profile):
    scroll_steps = 15
    record = create_profile(profile, source="continuous-pages.pdf", scroll_row=SEAM_ROW - scroll_steps)
    counter, shim = tmux_discard_counter(profile)

    def saved_row():
        return json.loads(record.read_text())["position"]["pdf_scroll_row"]

    def reader_uploads(data):
        return [
            (header, pixels)
            for header, pixels in graphics(data, frame_end=b"")
            if int(header[b"c"]) >= MIN_READER_COLUMNS
        ]

    with ghostty_tmux_session(binary, profile, extra_path=shim) as (terminal, base, _):
        wire = profile / "child.ansi"
        pipe = "cat > " + shlex.quote(str(wire))
        subprocess.run([*base, "pipe-pane", "-t", "graphics:0.0", pipe], check=True, timeout=TIMEOUT)

        terminal.send(b"\r")
        terminal.wait(PROBE)
        terminal.send(KITTY_REPLY)
        terminal.wait(lambda data: b"Saved papers" in data and FRAME_END in data)
        terminal.send(FOCUS_PDF + b"\r")
        terminal.wait(reader_uploads)

        start_offset = wire.stat().st_size

        def scroll_wire():
            return wire.read_bytes()[start_offset:]

        def incoming_uploads():
            data = scroll_wire()
            data = data.replace(b"\x1bPtmux;\x1b\x1b_G", b"\x1b_G")
            data = data.replace(b"\x1b\x1b\\\x1b\\", b"\x1b\\")
            return reader_uploads(data)

        terminal.send(b"j" * scroll_steps)
        terminal.wait(lambda _: incoming_uploads())
        initial_header, initial_pixels = incoming_uploads()[0]
        counter.write_text("unavailable\n")

        # The original viewport survives loss of the verified viewer.
        terminal.wait(b"Retry")
        assert saved_row() < SEAM_ROW
        assert kitty_row(0) not in scroll_wire()

        # A retained scroll updates only the row origins. Ghostty infers the
        # remaining columns without tmux forwarding a new grid of coordinates.
        last_row = SEAM_ROW - 1
        second_column = KITTY_PLACEHOLDER + (KITTY_COORDINATES[last_row] + KITTY_COORDINATES[1]).encode()
        assert kitty_row(last_row) in scroll_wire()
        assert second_column not in scroll_wire()

        counter.write_text("0\n")
        terminal.send(b"r")
        terminal.wait(lambda _: len(incoming_uploads()) >= 2)
        retry_header, retry_pixels = incoming_uploads()[1]
        assert retry_header[b"i"] != initial_header[b"i"]
        assert retry_pixels == initial_pixels

        counter.write_text("1\n")
        time.sleep(0.08)
        assert saved_row() < SEAM_ROW
        assert kitty_row(0) not in scroll_wire()

        terminal.wait(lambda _: incoming_uploads().count((retry_header, retry_pixels)) >= 2)
        terminal.wait(lambda _: kitty_row(0) in scroll_wire())

        deadline = time.monotonic() + TIMEOUT
        while saved_row() != SEAM_ROW:
            assert time.monotonic() < deadline, "Recovered seam was never presented"
            time.sleep(0.01)

        terminal.send(b"q")
        terminal.wait(b"DIDAKT_EXIT=0")


def test_ghostty_tmux_replays_a_retained_page_after_a_failed_turn(binary, profile):
    record = create_profile(profile, page=2, source="continuous-pages.pdf")
    counter, shim = tmux_discard_counter(profile)

    wrap_mutool(
        shim,
        'if [ "$page" = 3 ]; then\n'
        "  exit 1\n"
        "fi\n"
        'exec "$mutool" "$@"\n',
    )

    def reader_upload(data):
        for header, pixels in graphics(data, frame_end=b""):
            if int(header[b"c"]) >= MIN_READER_COLUMNS:
                return header, pixels

        return None

    with ghostty_tmux_session(binary, profile, extra_path=shim) as (terminal, base, _):
        terminal.send(b"\r")
        terminal.wait(PROBE)
        terminal.send(KITTY_REPLY)
        terminal.wait(lambda data: b"Saved papers" in data and FRAME_END in data)
        terminal.send(FOCUS_PDF + b"\r")
        initial = reader_upload(terminal.wait(reader_upload))

        counter.write_text("1\n")
        terminal.send(RIGHT)
        restored = terminal.wait(lambda data: initial in graphics(data, frame_end=b""))
        assert reader_upload(restored) == initial

        screen = subprocess.check_output(
            [*base, "capture-pane", "-p", "-t", "graphics:0.0"], timeout=TIMEOUT,
        )
        assert b"Retry" in screen
        assert json.loads(record.read_text())["position"]["page"] == 2

        terminal.send(b"q")
        terminal.wait(b"DIDAKT_EXIT=0")
        assert_tmux_passthrough(base, "off", inherited=True)
        assert_default_tmux_global_option(base)


def test_ghostty_tmux_interrupt_restores_pane_inheritance(binary, profile):
    create_profile(profile)
    with ghostty_tmux_session(binary, profile) as (terminal, base, pid_file):
        terminal.send(b"\r")
        terminal.wait(PROBE)
        terminal.send(KITTY_REPLY)
        terminal.wait(b"Saved papers")
        assert_tmux_passthrough(base, "all", inherited=False)

        os.kill(int(pid_file.read_text()), signal.SIGINT)
        terminal.wait(b"DIDAKT_EXIT=")
        assert_tmux_passthrough(base, "off", inherited=True)
        assert_default_tmux_global_option(base)


def test_ghostty_tmux_failed_probe_restores_pane_inheritance(binary, profile):
    create_profile(profile)
    with ghostty_tmux_session(binary, profile) as (terminal, base, _):
        terminal.send(b"\r")
        terminal.wait(PROBE)
        terminal.send(STATUS_REPLY)
        terminal.wait(b"Saved papers")

        assert_tmux_passthrough(base, "off", inherited=True)
        assert_default_tmux_global_option(base)
        terminal.send(FOCUS_PDF + b"\r")
        fallback = terminal.wait("▀".encode())
        assert graphic(fallback, frame_end=KITTY_PLACEHOLDER) is None

        terminal.send(b"q")
        terminal.wait(b"DIDAKT_EXIT=0")


def test_tmux_background_preserves_sibling_options(binary, profile):
    create_profile(profile)
    base = ["tmux", "-L", f"didakt-pdf-pty-{os.getpid()}-background", "-f", "/dev/null"]
    environment = terminal_environment("xterm-256color")
    command = shlex.join([str(binary), str(profile)])
    command += '; printf "\\nDIDAKT_EXIT=%s\\n" "$?"; IFS= read -r unused'

    def tmux(*arguments):
        output = subprocess.check_output(
            [*base, *arguments], env=environment, text=True, timeout=TIMEOUT,
        )
        return output.strip()

    def wait_for_pane(pane, marker):
        deadline = time.monotonic() + TIMEOUT
        screen = ""
        while time.monotonic() < deadline:
            screen = tmux("capture-pane", "-p", "-t", pane)
            if marker in screen:
                return
            time.sleep(0.02)

        raise AssertionError(f"Expected {marker!r} in pane {pane}. Last screen:\n{screen}")

    try:
        foreground = tmux(
            "new-session", "-d", "-P", "-F", "#{pane_id}",
            "-s", "graphics", "-x", "108", "-y", "40", "/bin/cat",
        )
        tmux("set-option", "-g", "allow-passthrough", "all")
        tmux("set-option", "-p", "-t", foreground, "allow-passthrough", "off")
        background = tmux("split-window", "-d", "-P", "-F", "#{pane_id}", "-t", foreground, command)

        wait_for_pane(background, "Saved papers")
        assert tmux("display-message", "-p", "-t", "graphics", "#{pane_id}") == foreground
        assert_tmux_passthrough(base, "off", inherited=False, pane=foreground)
        assert_tmux_passthrough(base, "all", inherited=True, pane=background)

        tmux("send-keys", "-t", background, "C-x", "p", "Enter")
        wait_for_pane(background, "▀")
        tmux("send-keys", "-t", background, "q")
        wait_for_pane(background, "DIDAKT_EXIT=0")
        assert_tmux_passthrough(base, "off", inherited=False, pane=foreground)
        assert_tmux_passthrough(base, "all", inherited=True, pane=background)
    finally:
        subprocess.run([*base, "kill-server"], capture_output=True)


def assert_tmux_passthrough(base, setting, inherited, pane="graphics:0.0"):
    option = ["-p", "-v", "-t", pane, "allow-passthrough"]
    local_setting = subprocess.check_output([*base, "show-options", *option], text=True).strip()
    expected_local = "" if inherited else setting
    assert local_setting == expected_local, (pane, expected_local, local_setting)

    effective_setting = subprocess.check_output(
        [*base, "show-options", "-A", *option], text=True,
    ).strip()
    assert effective_setting == setting


if __name__ == "__main__":
    if sys.argv[1:2] == ["--release"]:
        result = subprocess.run(
            [sys.executable, ROOT / "tests/pdf_pixel_smoke.py", *sys.argv[2:]],
        )
        sys.exit(result.returncode)

    from nested_reader_terminal import test_nested_herdr_retains_visible_pdf_pixels

    nested_smoke = test_nested_herdr_retains_visible_pdf_pixels
    with tempfile.TemporaryDirectory(prefix="didakt-pdf-pty-", dir="/tmp") as temporary:
        directory = Path(temporary)
        ghostty_tmux_tests = (
            test_ghostty_tmux_forwards_the_direct_page_raster,
            test_ghostty_tmux_replays_the_same_raster_after_output_is_discarded,
            test_ghostty_tmux_retains_the_previous_view_until_a_seam_upload_settles,
            test_ghostty_tmux_replays_a_retained_page_after_a_failed_turn,
            test_ghostty_tmux_interrupt_restores_pane_inheritance,
            test_ghostty_tmux_failed_probe_restores_pane_inheritance,
        )
        tmux_tests = (
            test_tmux_passthrough,
            test_tmux_background_preserves_sibling_options,
            *ghostty_tmux_tests,
        )
        tests = (
            test_retry,
            test_missing_mutool_offers_retry,
            test_resume,
            test_zoom_pan_and_resume_use_the_same_physical_page,
            test_trackpad_pans_both_axes_without_changing_zoom,
            test_zoom_reversal_keeps_the_original_row_on_reopen,
            test_resume_tracks_the_presented_page_during_a_pending_turn,
            test_question_capture_keeps_the_presented_page_during_a_pending_turn,
            test_native_seam_contains_both_image_only_pages,
            test_wheel_advances_and_reverses_the_original_page,
            test_rapid_reader_ticks_move_one_row_each_even_with_pointer_drift,
            test_reader_wheel_chain_clamps_at_the_top_before_reversing,
            test_queued_wheel_reports_do_not_gain_speed_while_draining,
            test_wheel_burst_reverses_across_the_seam_before_the_next_key,
            test_help_does_not_retire_or_reupload_displayed_pages,
            test_herdr_uses_kitty_without_opt_in,
            test_herdr_scroll_repositions_retained_page,
            test_herdr_seam_separates_retained_placements,
            test_herdr_dialog_restores_the_native_placement,
            test_hidpi_reader_uploads_the_full_cell_grid_after_zoom,
            test_herdr_resize_replays_placement_after_clear,
            test_text_extraction_failure_keeps_the_raster_reader,
            *tmux_tests,
        )

        runner = None
        for test in (*tests, nested_smoke):
            if sys.argv[1:] and test.__name__ not in sys.argv[1:]:
                continue

            if test in tmux_tests and not shutil.which("tmux"):
                print(f"{test.__name__} skipped. tmux is unavailable.")
                continue

            if test in ghostty_tmux_tests:
                infocmp = shutil.which("infocmp")
                if not infocmp or subprocess.run(
                    [infocmp, "-x", "xterm-ghostty"], capture_output=True, check=False,
                ).returncode:
                    print(f"{test.__name__} skipped. xterm-ghostty terminfo is unavailable.")
                    continue

            if test is nested_smoke:
                if not shutil.which("herdr") or not shutil.which("tmux"):
                    print(f"{test.__name__} skipped. Herdr and tmux are required.")
                    continue

                test(directory / "nested")
            elif test is test_question_capture_keeps_the_presented_page_during_a_pending_turn:
                questions_runner = build_fixture_runner(directory, project_questions=True)
                test(questions_runner, directory / test.__name__)
            else:
                if runner is None:
                    runner = build_fixture_runner(directory)
                test(runner, directory / test.__name__)

            print(f"{test.__name__} passed")
