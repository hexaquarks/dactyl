"""Run the release PDF pixel gate (macOS, windowless Ghostty).

Run with --help for the standalone candidate/build invocation.
"""

import argparse
from contextlib import contextmanager
from dataclasses import dataclass
from hashlib import file_digest
import json
import os
from pathlib import Path
import pwd
import re
import selectors
import shlex
import shutil
import subprocess
import sys
import time

from pdf_terminal import build_fixture_runner

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "tests/fixtures/pixel-smoke.pdf"
FEED = ROOT / "tests/fixtures/arxiv/pixel-smoke.xml"
SURFACE_SOURCE = ROOT / "tests/support/ghostty_surface.m"
PTY_SIZE_GUARD = ROOT / "tests/support/wait_for_pty_size.py"
GHOSTTY_RESOURCES = Path("/Applications/Ghostty.app/Contents/Resources")
WIDTH, HEIGHT = 1280, 720
REPLY_TIMEOUT_SECONDS = 10
PTY_SIZE_TIMEOUT_SECONDS = 10
STAGE_TIMEOUT_SECONDS = 22
POLL_INTERVAL_SECONDS = 0.18
MIN_THUMBNAIL_INK_PIXELS = 4
MIN_READER_INK_PIXELS = 50
MIN_WHITE_CONTOURS_PER_COLOR = 3
MIN_WHITE_CHANNEL = 220

BROWSE_QUERY = "figures"
BROWSE_ID = "2501.34567v1"
SECOND_BROWSE_ID = "2501.45678v1"
SAVED_ID = "2501.01234v1"
SAVED_TITLE = "Field survey profiles"
SECOND_SAVED_ID = "2501.23456v1"
SECOND_SAVED_TITLE = "Field survey comparison"

PAGE_ONE = ("red", "green", "violet")
PAGE_TWO = ("violet", "red", "green")
# Ignore the chrome and neighboring panels. Bounds are fractions of the fixed native viewport.
SAVED_TOP = (0.22, 0.13, 0.48, 0.29)
SAVED_BOTTOM = (0.22, 0.33, 0.48, 0.49)
BROWSE = (0.64, 0.15, 0.98, 0.62)
READER = (0.19, 0.10, 0.65, 0.67)

FRAMEWORKS = (
    "Cocoa", "Carbon", "CoreImage", "IOSurface", "QuartzCore", "Metal", "IOKit",
    "CoreVideo", "CoreText", "UniformTypeIdentifiers", "AVFoundation",
)


def arguments():
    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog="Requires macOS, Python 3.11+, Poppler, MuPDF tools, FFmpeg and the GhosttyKit SDK. "
               "The application sessions are offline. The release executable checks Saved and reader pixels, "
               "and the same-revision offline fixture runner exercises Browse's production UI and PDF renderer.",
    )
    candidate = parser.add_mutually_exclusive_group(required=True)
    candidate.add_argument("--candidate-checkout", type=Path, help="Git checkout to build at --sha.")
    candidate.add_argument(
        "--fixture-binary", type=Path, help="Pinned offline fixture runner already built from --sha.",
    )
    parser.add_argument("--binary", type=Path, help="Pinned production Dactyl executable to test.")
    parser.add_argument(
        "--target-dir", type=Path, help="Dedicated Cargo target directory for the offline fixture build.",
    )
    parser.add_argument("--sha", required=True, help="Full candidate Git SHA.")
    parser.add_argument("--binary-sha256", help="Required SHA-256 for a pinned production executable.")
    parser.add_argument("--fixture-sha256", help="Required SHA-256 for a pinned offline runner.")
    parser.add_argument("--evidence", type=Path, required=True, help="New directory for PNGs and logs.")
    parser.add_argument(
        "--ghostty-kit", type=Path, required=True,
        help="Ghostty 1.3.1 GhosttyKit.xcframework macOS slice (contains Headers and libghostty.a).",
    )
    parser.add_argument(
        "--ghostty-resources", type=Path, default=GHOSTTY_RESOURCES,
        help="Ghostty app Contents/Resources directory.",
    )
    parsed = parser.parse_args()

    if not re.fullmatch(r"[0-9a-f]{40}", parsed.sha):
        parser.error("--sha must be the full 40-character lowercase commit SHA")
    if parsed.fixture_binary and not parsed.binary:
        parser.error("--fixture-binary requires a production --binary from the same revision")

    for name, executable, checksum in (
        ("binary", parsed.binary, parsed.binary_sha256),
        ("fixture", parsed.fixture_binary, parsed.fixture_sha256),
    ):
        if bool(executable) != bool(checksum) or (checksum and not re.fullmatch(r"[0-9a-f]{64}", checksum)):
            parser.error(f"Provide --{name}-sha256 with its executable and a 64-character lowercase digest")

    return parsed


def log(message):
    print(message, flush=True)


def digest(path):
    with path.open("rb") as file:
        return file_digest(file, "sha256").hexdigest()


def validate_candidate(checkout, sha):
    head = subprocess.check_output(["git", "-C", checkout, "rev-parse", "HEAD"], text=True).strip()
    if head != sha:
        raise ValueError(f"Candidate checkout HEAD is {head}, expected {sha}")

    tracked_changes = subprocess.check_output(
        ["git", "-C", checkout, "status", "--porcelain", "--untracked-files=no"], text=True,
    )
    if tracked_changes:
        raise ValueError("Candidate checkout has tracked changes")


def prepare_candidate(args, output):
    checkout = args.candidate_checkout
    if checkout:
        checkout = checkout.resolve(strict=True)
        validate_candidate(checkout, args.sha)

    build_target = output / "build-target"
    if args.binary:
        source = args.binary.resolve(strict=True)
    else:
        subprocess.run(
            [
                "cargo", "build", "--locked", "--offline", "--release",
                "--bin", "dactyl", "--target-dir", build_target,
            ],
            cwd=checkout, check=True,
        )
        source = build_target / "release/dactyl"

    executable = output / "dactyl"
    shutil.copy2(source, executable)
    actual = digest(executable)
    if args.binary_sha256 and args.binary_sha256 != actual:
        raise ValueError(f"Candidate executable SHA-256 is {actual}, expected {args.binary_sha256}")

    # Old release binaries have no way to replace the arXiv transport. For Browse, the
    # existing terminal harness injects one local Atom completion into the same event loop.
    if args.fixture_binary:
        fixture_source = args.fixture_binary.resolve(strict=True)
    else:
        runner_source = output / "fixture-source"
        runner_source.mkdir()
        target = (args.target_dir or build_target).resolve()
        fixture_source = build_fixture_runner(
            runner_source, FEED.read_text(), source_root=checkout, target=target,
        )
        validate_candidate(checkout, args.sha)

    fixture = output / "dactyl-browse-fixture"
    shutil.copy2(fixture_source, fixture)
    fixture_digest = digest(fixture)
    if args.fixture_sha256 and args.fixture_sha256 != fixture_digest:
        raise ValueError(f"Offline fixture executable SHA-256 is {fixture_digest}, expected {args.fixture_sha256}")

    log(f"Candidate Git SHA {args.sha}; executable SHA-256 {actual}")
    log(f"Offline fixture executable SHA-256 {fixture_digest}")
    (output / "candidate.json").write_text(json.dumps({
        "git_sha": args.sha,
        "binary_sha256": actual,
        "binary_source": str(source),
        "browse_runner_sha256": fixture_digest,
        "browse_runner_source": str(fixture_source),
        "checkout": str(checkout) if checkout else None,
        "pdf_fixture_sha256": digest(FIXTURE),
        "atom_fixture_sha256": digest(FEED),
    }, indent=2) + "\n")

    return executable, fixture


def build_surface(kit, output):
    kit = kit.resolve(strict=True)
    surface = output / "ghostty-surface"
    frameworks = [part for name in FRAMEWORKS for part in ("-framework", name)]
    subprocess.run([
        "clang", "-fobjc-arc", SURFACE_SOURCE, "-I", kit / "Headers", kit / "libghostty.a",
        "-o", surface, *frameworks, "-lc++", "-lz",
    ], check=True)

    return surface


def seed_profile(output, *, production):
    home = output / "private-home"
    if production:
        library = home / "Library/Application Support/dactyl/library"
        cache = home / "Library/Caches/dactyl/pdf"
    else:
        library = output / "fixture-profile/library"
        cache = output / "fixture-profile/pdf"
        home.mkdir()

    library.mkdir(parents=True)
    cache.mkdir(parents=True)

    for paper_id, title in ((SAVED_ID, SAVED_TITLE), (SECOND_SAVED_ID, SECOND_SAVED_TITLE)):
        arxiv_id, version = paper_id.split("v")
        record = {
            "paper": {
                "id": {
                    "arxiv_id": arxiv_id,
                    "version": int(version),
                },
                "title": title,
                "authors": ["Fixture author"],
                "summary": "Local field survey for PDF pixel smoke",
                "categories": ["astro-ph.GA"],
                "pdf_url": "offline",
                "published_at": [2025, 1, 0, 0, 0, 0, 0, 0, 0],
            },
            "position": {
                "page": 1,
                "pdf_scroll_row": 0,
            },
        }
        (library / f"{paper_id}.json").write_text(json.dumps(record, indent=2) + "\n")

    shutil.copyfile(FIXTURE, cache / f"{SAVED_ID}.pdf")
    shutil.copyfile(FIXTURE, cache / f"{BROWSE_ID}.pdf")
    subprocess.run([
        "pdfseparate", "-f", "2", "-l", "2", FIXTURE, output / "fixture-page-%d.pdf",
    ], check=True)
    second_page = output / "fixture-page-2.pdf"
    shutil.copyfile(second_page, cache / f"{SECOND_SAVED_ID}.pdf")
    second_page.replace(cache / f"{SECOND_BROWSE_ID}.pdf")
    log(f"Isolated library {library}")
    log(f"Isolated PDF cache {cache}")

    return home


def isolated_launch(app_command, home, output, resources):
    account_home = Path(pwd.getpwuid(os.getuid()).pw_dir).resolve()
    user_homes = sorted({account_home, Path.home().resolve()})
    blocked_homes = " ".join(f"(subpath {json.dumps(str(path))})" for path in user_homes)
    sandbox = output / "dactyl.sb"
    sandbox.write_text(f"""(version 1)
(allow default)
(deny file-read-data file-write* {blocked_homes})
(allow file-read* file-write* (subpath {json.dumps(str(output))}))
(allow file-read* (literal {json.dumps(app_command[0])}))
(deny mach-lookup
    (global-name "com.apple.securityd")
    (global-name "com.apple.trustd")
    (global-name "com.apple.securityd.xpc")
    (global-name "com.apple.SecurityServer")
    (global-name "com.apple.security.agent"))
(deny network*)
""")

    # Ghostty launches a login process on macOS. Set the private variables directly before
    # exec so the real binary cannot resolve Dactyl's normal Application Support or cache.
    temporary = output / "tmp"
    temporary.mkdir()
    environment = {
        "HOME": str(home),
        "TMPDIR": str(temporary),
        "CFFIXED_USER_HOME": str(home),
        "SHELL": "/bin/sh",
        "LANG": "en_US.UTF-8",
        "PATH": os.environ["PATH"],
        "TERMINFO": str(resources / "terminfo"),
        "GHOSTTY_RESOURCES_DIR": str(resources / "ghostty"),
        "XDG_CONFIG_HOME": str(home / "config"),
        "XDG_CACHE_HOME": str(home / "cache"),
        "XDG_DATA_HOME": str(home / "data"),
        "XDG_STATE_HOME": str(home / "state"),
    }
    launch = [
        "/usr/bin/script", "-qF", str(output / "terminal-wire.log"),
        "/usr/bin/sandbox-exec", "-f", str(sandbox),
        "/usr/bin/env", *(f"{key}={value}" for key, value in environment.items()),
        *app_command,
    ]

    return shlex.join(launch), environment


class Surface:
    def __init__(self, process, selector, output):
        self.process = process
        self.selector = selector
        self.output = output
        self.probe = output / "last-frame.png"

    def read_reply(self):
        if not self.selector.select(REPLY_TIMEOUT_SECONDS):
            raise TimeoutError("Windowless Ghostty did not reply. See ghostty.log.")

        reply = self.process.stdout.readline()
        if not reply:
            raise RuntimeError("Windowless Ghostty exited. See ghostty.log.")

        return reply.strip()

    def command(self, command, expected="OK"):
        self.process.stdin.write(command + "\n")
        self.process.stdin.flush()
        reply = self.read_reply()
        if expected is not None and reply != expected:
            raise RuntimeError(f"Ghostty {command!r} returned {reply!r}")

        return reply

    def keys(self, *keys):
        for key in keys:
            self.command(key)

    def capture(self, label, checks, *, browse_starts_at=None):
        started = time.monotonic()
        deadline = started + STAGE_TIMEOUT_SECONDS
        observations = {}
        while time.monotonic() < deadline:
            if self.command(f"snapshot {self.probe}", expected=None) == "OK":
                image = decode_frame(self.probe)
                observations = {check.name: chart_observation(image, check) for check in checks}
                if browse_starts_at is None:
                    complete = all(result["matched"] for result in observations.values())
                else:
                    complete = self.browse_is_visible(browse_starts_at, observations)

                if complete:
                    path = self.output / f"{label}.png"
                    shutil.copyfile(self.probe, path)
                    elapsed = time.monotonic() - started
                    log(f"PASS {label} ({elapsed:.2f}s): {json.dumps(observations)}")
                    return

            time.sleep(POLL_INTERVAL_SECONDS)

        raise AssertionError(f"{label}: chart check failed: {json.dumps(observations)}")

    def browse_is_visible(self, offset, observations):
        # Require a newly painted Browse heading and an empty reader region, so a
        # wrong page or an incompletely occluded image cannot count as hidden.
        with (self.output / "terminal-wire.log").open("rb") as wire:
            wire.seek(offset)
            output = wire.read()

        no_fixture_ink = all(result["max_ink_on_a_row"] == 0 for result in observations.values())
        browse_heading = b"Categories" in output or b"Subjects" in output

        return no_fixture_ink and browse_heading


@contextmanager
def windowless_surface(surface, launch, environment, output):
    # An unattached Ghostty view must draw even when macOS has no active display.
    config = output / "ghostty.conf"
    config.write_text("window-vsync = false\n")

    # BSD script copies the outer PTY size once. Wait for the actual PTY to
    # receive Ghostty's asynchronous resize before launching it.
    expected_size = output / "pty-size"
    guard = shlex.join([
        sys.executable, "-I", str(PTY_SIZE_GUARD), str(expected_size), str(PTY_SIZE_TIMEOUT_SECONDS),
    ])
    guarded_launch = f"{guard} {launch}"

    with (output / "ghostty.log").open("w") as stderr, selectors.DefaultSelector() as selector:
        process = subprocess.Popen(
            [surface, guarded_launch, str(WIDTH), str(HEIGHT), config],
            env=environment, cwd=output, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=stderr, text=True,
        )
        try:
            selector.register(process.stdout, selectors.EVENT_READ)
            terminal = Surface(process, selector, output)
            if terminal.read_reply() != "READY":
                raise RuntimeError("Windowless Ghostty failed to start. See ghostty.log.")

            viewport = terminal.command("size", expected=None)
            log(f"Native Ghostty viewport {viewport}")
            grid = re.match(r"(\d+)x(\d+) cells, ", viewport)
            if grid is None:
                raise RuntimeError(f"Ghostty reported an invalid viewport: {viewport}")

            columns, rows = grid.groups()
            staged_size = expected_size.with_suffix(".tmp")
            staged_size.write_text(f"{rows} {columns}\n")
            staged_size.replace(expected_size)

            yield terminal
        finally:
            if process.poll() is None:
                try:
                    process.stdin.write("exit\n")
                    process.stdin.flush()
                    process.wait(timeout=REPLY_TIMEOUT_SECONDS)
                except (OSError, subprocess.TimeoutExpired):
                    process.kill()
                    process.wait(timeout=REPLY_TIMEOUT_SECONDS)
            process.stdin.close()
            process.stdout.close()


def decode_frame(path):
    image = subprocess.check_output([
        "ffmpeg", "-v", "error", "-i", path, "-f", "rawvideo", "-pix_fmt", "rgb24", "-",
    ], timeout=REPLY_TIMEOUT_SECONDS)
    if len(image) != WIDTH * HEIGHT * 3:
        raise ValueError(f"Unexpected screenshot size: {len(image)} bytes")

    return image


def chart_color(red, green, blue):
    # Dactyl chrome is monochrome/blue. The distinct saturated fixture inks are
    # tolerant of antialiasing and the Ghostty sRGB conversion.
    if red > 135 and red > 2 * max(green, blue):
        return "red"
    if green > 110 and green > 1.6 * max(red, blue):
        return "green"
    if blue > 135 and red > 90 and min(red, blue) > 1.65 * green:
        return "violet"
    return None


def scan_chart_row(image, left, right, y):
    sequence = []
    ink = {}
    white = set()
    for x in range(left, right):
        start = (y * WIDTH + x) * 3
        red, green, blue = image[start:start + 3]
        color = chart_color(red, green, blue)
        if color:
            if not sequence or sequence[-1] != color:
                sequence.append(color)
            ink.setdefault(color, []).append(x)
        elif min(red, green, blue) >= MIN_WHITE_CHANNEL:
            white.add(x)

    return sequence, ink, white


def white_contours(ink_positions, white):
    # Count distinct white lines between colored pixels of the same chart panel.
    return sum(
        any(x in white for x in range(left + 1, right))
        for left, right in zip(ink_positions, ink_positions[1:])
    )


@dataclass(frozen=True)
class Chart:
    name: str
    region: tuple[float, float, float, float]
    order: tuple[str, str, str]
    min_ink: int = MIN_THUMBNAIL_INK_PIXELS


def chart_observation(image, chart):
    left, top, right, bottom = (
        int(ratio * edge) for ratio, edge in zip(chart.region, (WIDTH, HEIGHT, WIDTH, HEIGHT))
    )
    strongest_row = {
        "expected": chart.order,
        "observed": [],
        "minimum_ink_pixels": 0,
        "minimum_white_contours": 0,
        "row": None,
        "matched": False,
    }
    strongest_score = (0, 0)
    max_ink = 0
    for y in range(top, bottom):
        sequence, ink, white = scan_chart_row(image, left, right, y)
        max_ink = max(max_ink, sum(len(positions) for positions in ink.values()))
        minimum_ink = min(len(ink.get(color, ())) for color in chart.order)
        minimum_contours = min(white_contours(ink.get(color, ()), white) for color in chart.order)
        score = (minimum_contours, minimum_ink)

        # Three inks must share a scanline in the expected order and retain fine contour
        # lines. A tiny cover cannot satisfy the reader's larger chart threshold.
        matched = (
            tuple(sequence) == chart.order
            and minimum_ink >= chart.min_ink
            and minimum_contours >= MIN_WHITE_CONTOURS_PER_COLOR
        )
        if matched or score > strongest_score:
            strongest_row.update(
                observed=sequence, minimum_ink_pixels=minimum_ink,
                minimum_white_contours=minimum_contours, row=y, matched=matched,
            )
            strongest_score = score

        if matched:
            break

    strongest_row["max_ink_on_a_row"] = max_ink

    return strongest_row


SAVED_COVERS = (
    Chart("comparison cover", SAVED_TOP, PAGE_TWO),
    Chart("profiles cover", SAVED_BOTTOM, PAGE_ONE),
)
BROWSE_PAGE_ONE = (Chart("first result", BROWSE, PAGE_ONE),)
BROWSE_PAGE_TWO = (Chart("second result", BROWSE, PAGE_TWO),)
READER_PAGE_ONE = (Chart("physical page one", READER, PAGE_ONE, MIN_READER_INK_PIXELS),)
READER_PAGE_TWO = (Chart("physical page two", READER, PAGE_TWO, MIN_READER_INK_PIXELS),)


def exercise_production(terminal):
    terminal.capture("01-saved-thumbnails", SAVED_COVERS)

    terminal.keys("ctrl-x", "p", "down", "enter")
    terminal.capture("02-reader-page-one", READER_PAGE_ONE)
    terminal.keys("right")
    terminal.capture("03-reader-page-two", READER_PAGE_TWO)

    wire = terminal.output / "terminal-wire.log"
    offset = wire.stat().st_size
    terminal.keys("ctrl-x", "n")
    terminal.capture("04-browse-hides-reader", READER_PAGE_TWO, browse_starts_at=offset)
    terminal.keys("escape")
    terminal.capture("05-reader-page-restored", READER_PAGE_TWO)
    terminal.keys("escape")
    terminal.capture("06-saved-thumbnails-restored", SAVED_COVERS)


def exercise_browse(terminal):
    terminal.capture("01-saved-before-browse", SAVED_COVERS)

    terminal.keys("ctrl-x", "n")
    terminal.keys("search")
    terminal.command(f"text {BROWSE_QUERY}")
    terminal.keys("enter")
    terminal.capture("02-browse-first-preview", BROWSE_PAGE_ONE)
    terminal.keys("down")
    terminal.capture("03-browse-second-preview", BROWSE_PAGE_TWO)
    terminal.keys("up")
    terminal.capture("04-browse-first-preview-restored", BROWSE_PAGE_ONE)

    terminal.keys("enter")
    terminal.capture("05-reader-from-browse", READER_PAGE_ONE)
    terminal.keys("escape")
    terminal.capture("06-browse-preview-after-reader", BROWSE_PAGE_ONE)
    terminal.keys("escape")
    terminal.capture("07-saved-after-browse", SAVED_COVERS)


def run_session(executable, surface, resources, output, *, production):
    output.mkdir()
    log(f"Session {output.name}")
    home = seed_profile(output, production=production)
    app_command = [str(executable)]
    if not production:
        app_command.append(str(output / "fixture-profile"))

    launch, environment = isolated_launch(app_command, home, output, resources)
    with windowless_surface(surface, launch, environment, output) as terminal:
        if production:
            exercise_production(terminal)
        else:
            exercise_browse(terminal)


def main():
    args = arguments()
    if sys.platform != "darwin":
        raise RuntimeError("The native PDF pixel gate requires macOS and GhosttyKit")

    output = args.evidence.resolve()
    output.mkdir(mode=0o700)
    log(f"Evidence {output}")
    executable, fixture = prepare_candidate(args, output)
    surface = build_surface(args.ghostty_kit, output)
    resources = args.ghostty_resources.resolve()
    run_session(executable, surface, resources, output / "production", production=True)
    run_session(fixture, surface, resources, output / "offline-browse", production=False)

    log("PASS native PDF pixel smoke")


if __name__ == "__main__":
    try:
        main()
    except (AssertionError, OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(f"FAIL native PDF pixel smoke: {error}")
