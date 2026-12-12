"""Compare CLI renderers in Dactyl's release reader. Run on macOS with --help."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import re
import select
import shutil
import statistics
import subprocess
import sys
import time

from pdf_pixel_smoke import digest
from pdf_terminal import (
    DOWN, FOCUS_PDF, FRAME_END, KITTY_REPLY, PROBE, RIGHT, ROOT, TIMEOUT, UP,
    WHEEL_DOWN_PAPER, WHEEL_UP_PAPER, build_fixture_runner, create_profile, graphics,
    herdr_placements, run_in_pty, terminal_environment,
)

ENGINES = ("poppler", "mupdf")
PAGES = (1, 2, 3)
READER_EDGE = 1600
RASTER_ROUNDING_PIXELS = 1
WIDE = (28, 120)
COMPACT = (18, 88)
KIB = 1024
MIB = KIB * KIB
BURST_TICKS = 4
SEAM_REPEATS = 3
RESIZE_REPEATS = 2
LEFT = b"\x1b[D"


def command_output(*command):
    return subprocess.check_output(command, stderr=subprocess.STDOUT, text=True).strip()


def tools_on_path():
    programs = {name: shutil.which(name) for name in ("pdfinfo", "pdftoppm", "pdftotext", "mutool")}
    missing = [name for name, path in programs.items() if path is None]
    if missing:
        raise SystemExit(f"Missing tools: {', '.join(missing)}")

    return programs


def timed_command(command):
    # BSD time reports the subprocess peak RSS in bytes. Wall time includes startup and output.
    started = time.perf_counter()
    result = subprocess.run(
        ["/usr/bin/time", "-l", *command], capture_output=True, check=True, timeout=TIMEOUT,
    )
    elapsed = (time.perf_counter() - started) * 1000
    peak = re.search(rb"^\s*(\d+)\s+maximum resident set size", result.stderr, re.MULTILINE)
    if peak is None:
        raise RuntimeError("Expected macOS /usr/bin/time -l to report maximum resident set size")

    return {"ms": elapsed, "peak_mib": int(peak[1]) / MIB, "stdout_bytes": len(result.stdout)}


def raster_command(engine, tools, pdf, page, ppm):
    page_number = str(page)
    edge = str(READER_EDGE)
    if engine == "poppler":
        return [
            tools["pdftoppm"], "-f", page_number, "-l", page_number, "-singlefile",
            "-cropbox", "-scale-to", edge, pdf, ppm.with_suffix(""),
        ]

    return [
        tools["mutool"], "draw", "-q", "-F", "pnm", "-c", "rgb", "-b", "CropBox",
        "-w", edge, "-h", edge, "-o", ppm, pdf, page_number,
    ]


def rgb_size(ppm):
    with ppm.open("rb") as stream:
        if stream.readline().strip() != b"P6":
            raise ValueError(f"{ppm} is not a binary RGB PPM")

        width, height = map(int, stream.readline().split())
        if stream.readline().strip() != b"255" or ppm.stat().st_size - stream.tell() != width * height * 3:
            raise ValueError(f"{ppm} does not contain the expected RGB pixels")

    return width, height


def measure_commands(pdf, tools, output, repeats):
    records = []
    for trial in range(repeats):
        order = ENGINES if trial % 2 == 0 else ENGINES[::-1]
        for page in PAGES:
            geometry = {}
            for engine in order:
                ppm = output / f"{engine}-page-{page}.ppm"
                result = timed_command(raster_command(engine, tools, pdf, page, ppm))
                geometry[engine] = rgb_size(ppm)
                records.append(dict(result, engine=engine, phase="raster", trial=trial,
                                    page=page, pixels=geometry[engine]))

            for poppler, mupdf in zip(geometry["poppler"], geometry["mupdf"]):
                if abs(poppler - mupdf) > RASTER_ROUNDING_PIXELS:
                    raise ValueError(f"Rasters have different geometry on page {page}: {geometry}")

        text_commands = {
            "poppler": [tools["pdftotext"], "-enc", "UTF-8", pdf, "-"],
            "mupdf": [tools["mutool"], "draw", "-q", "-F", "txt", "-o", "-", pdf],
        }
        for engine in order:
            result = timed_command(text_commands[engine])
            records.append(dict(result, engine=engine, phase="extract", trial=trial))

    return records


class Reader:
    def __init__(self, terminal, output):
        self.terminal = terminal
        self.output = output
        self.pending = bytearray()
        self.records = []
        self.rasters = output / "rasters.log"

    def next_frame(self, deadline):
        while True:
            end = self.pending.find(FRAME_END)
            if end >= 0:
                frame_end = end + len(FRAME_END)
                frame = bytes(self.pending[:frame_end])
                del self.pending[:frame_end]
                return frame

            remaining = max(0, deadline - time.monotonic())
            ready, _, _ = select.select([self.terminal.fd], [], [], remaining)
            if not ready:
                raise TimeoutError("No complete graphic frame")

            self.pending.extend(os.read(self.terminal.fd, 65536))

    def move(self, label, action, accept, *, cached=False):
        raster_offset = self.rasters.stat().st_size
        started = time.monotonic()
        deadline = started + TIMEOUT
        action()
        frames = 0
        hidden = 0
        transmissions = 0
        while True:
            if time.monotonic() >= deadline:
                raise TimeoutError(f"{label}: no matching placement")

            try:
                frame = self.next_frame(deadline)
            except TimeoutError as error:
                raise TimeoutError(f"{label}: no matching placement") from error
            elapsed = (time.monotonic() - started) * 1000

            placements = herdr_placements(frame)
            transmissions += frame.count(b"\x1b_Ga=t,")
            frames += 1
            if not placements and b"\x1b_Ga=d," in frame:
                hidden += 1
            if placements and accept(placements):
                break

        uploads = list(graphics(frame))
        if cached and (hidden or transmissions):
            raise AssertionError(f"{label}: cached movement hid or uploaded a page")

        with self.rasters.open() as log:
            log.seek(raster_offset)
            requests = log.read().splitlines()

        rss_kib = int(command_output("/bin/ps", "-o", "rss=", "-p", str(self.terminal.pid)))
        self.records.append({
            "phase": label,
            "ms": elapsed,
            "frames": frames,
            "frames_with_delete_and_no_placement": hidden,
            "uploads_in_result": len(uploads),
            "uploads_across_frames": transmissions,
            "raster_starts_during_input_to_frame": requests,
            "rss_mib": rss_kib / KIB,
            "placements": [
                {key.decode(): value.decode() for key, value in placement.items()}
                for placement in placements
            ],
        })
        return placements, uploads

    def key(self, label, keys, accept, *, cached=False):
        return self.move(label, lambda: self.terminal.send(keys), accept, cached=cached)


def page_id(placements):
    return placements[0][b"i"]


def page_top(placements):
    return len(placements) == 1 and int(placements[0].get(b"y", b"0")) == 0


def save_uploads(output, label, uploads):
    if not uploads:
        raise AssertionError(f"{label} did not transmit page pixels")

    for index, (header, rgba) in enumerate(uploads, start=1):
        width, height = int(header[b"s"]), int(header[b"v"])
        rgb = bytearray(width * height * 3)
        for offset in range(3):
            rgb[offset::3] = rgba[offset::4]

        if min(rgb) == max(rgb):
            raise AssertionError(f"{label} uploaded a uniform raster")

        (output / f"{label}-{index}.ppm").write_bytes(f"P6\n{width} {height}\n255\n".encode() + rgb)


def turn_and_reverse(reader):
    first, pixels = reader.key("cold_open", FOCUS_PDF + b"\r", page_top)
    save_uploads(reader.output, "reader-first", pixels)
    first_id = page_id(first)

    second, pixels = reader.key("first_forward", RIGHT, lambda view: page_top(view) and page_id(view) != first_id)
    save_uploads(reader.output, "reader-second", pixels)
    second_id = page_id(second)

    reader.key("cached_back", LEFT, lambda view: page_top(view) and page_id(view) == first_id, cached=True)
    reader.key("cached_forward", RIGHT, lambda view: page_top(view) and page_id(view) == second_id, cached=True)
    return first_id, second_id


def cross_seam(reader, first_id, second_id, down, up, name):
    def seam(view):
        return [p[b"i"] for p in view] == [first_id, second_id]

    def next_page(view):
        return page_top(view) and page_id(view) == second_id

    last_row, _ = reader.key(f"{name}_reverse", up, seam, cached=True)
    reader.key(f"{name}_forward", down, next_page, cached=True)

    # Both bursts reverse between frames. Their net displacement is one row.
    for _ in range(SEAM_REPEATS):
        reader.key(
            f"{name}_burst_reverse", up * BURST_TICKS + down * (BURST_TICKS - 1),
            lambda view: view == last_row, cached=True,
        )
        reader.key(
            f"{name}_burst_forward", down * BURST_TICKS + up * (BURST_TICKS - 1),
            next_page, cached=True,
        )


def resize_and_revisit(reader, second_id):
    def wide_page_two(view):
        return page_top(view) and page_id(view) == second_id

    compact, _ = reader.move(
        "resize_compact", lambda: reader.terminal.resize(*COMPACT),
        lambda view: page_top(view) and page_id(view) != second_id,
    )
    reader.move("resize_wide", lambda: reader.terminal.resize(*WIDE), wide_page_two)

    compact_id = page_id(compact)
    for _ in range(RESIZE_REPEATS):
        reader.move(
            "resize_compact_revisit", lambda: reader.terminal.resize(*COMPACT),
            lambda view: page_top(view) and page_id(view) == compact_id,
        )
        reader.move("resize_wide_revisit", lambda: reader.terminal.resize(*WIDE), wide_page_two)


def measure_reader(binary, pdf, tools, shim, output, engine):
    output.mkdir()
    record = create_profile(output / "profile", source=pdf)
    paper = json.loads(record.read_text())
    paper["paper"]["title"] = pdf.stem
    record.write_text(json.dumps(paper))

    home = output / "home"
    home.mkdir()
    temporary = output / "tmp"
    temporary.mkdir()
    rasters = output / "rasters.log"
    rasters.touch()
    environment = terminal_environment("xterm-256color")
    environment.update(
        HERDR_PANE_ID="benchmark:p1", TERM_PROGRAM="herdr",
        HOME=str(home), CFFIXED_USER_HOME=str(home), TMPDIR=str(temporary),
        XDG_CONFIG_HOME=str(home / "config"), XDG_CACHE_HOME=str(home / "cache"),
        XDG_DATA_HOME=str(home / "data"), XDG_STATE_HOME=str(home / "state"),
        PATH=f"{shim}{os.pathsep}{environment['PATH']}",
        DACTYL_BENCH_ENGINE=engine, DACTYL_BENCH_RASTERS=str(rasters),
        DACTYL_BENCH_POPPLER=tools["pdftoppm"], DACTYL_BENCH_MUTOOL=tools["mutool"],
    )

    with run_in_pty([binary, output / "profile"], environment, *WIDE) as (terminal, process):
        terminal.wait(PROBE)
        terminal.send(KITTY_REPLY)
        terminal.wait(lambda data: b"Browse arXiv" in data and FRAME_END in data)

        reader = Reader(terminal, output)
        first_id, second_id = turn_and_reverse(reader)
        cross_seam(reader, first_id, second_id, DOWN, UP, "key")
        cross_seam(reader, first_id, second_id, WHEEL_DOWN_PAPER, WHEEL_UP_PAPER, "wheel")
        resize_and_revisit(reader, second_id)

        terminal.send(b"s")
        terminal.wait(FRAME_END)
        terminal.quit()
        if process.wait(timeout=TIMEOUT) != 0:
            raise RuntimeError("Reader exited unsuccessfully")

    position = json.loads(record.read_text())["position"]
    if position["page"] != 2 or position["pdf_scroll_row"] != 0:
        raise AssertionError(f"Expected page two at its top after resize, got {position}")

    requests = Counter(rasters.read_text().splitlines())
    return reader.records, dict(requests)


def report(records):
    for phase in dict.fromkeys(record["phase"] for record in records):
        for engine in ENGINES:
            values = [record for record in records if (record["phase"], record["engine"]) == (phase, engine)]
            elapsed = [record["ms"] for record in values]
            if elapsed:
                rss = max(value.get("peak_mib", value.get("rss_mib", 0)) for value in values)
                print(f"{phase:22} {engine:7} n={len(values):2} "
                      f"{statistics.median(elapsed):7.2f} ms median "
                      f"[{min(elapsed):.2f}, {max(elapsed):.2f}]  max RSS {rss:.1f} MiB", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pdf", type=Path, nargs="+", help="Local research PDFs with at least three pages")
    parser.add_argument("--output", type=Path, required=True, help="New directory for raw results and captures")
    parser.add_argument("--target", type=Path, help="Cargo target directory for the offline release build")
    parser.add_argument("--repeats", type=int, default=3, help="Trials per paper and renderer (default: 3)")
    args = parser.parse_args()
    if sys.platform != "darwin":
        parser.error("This benchmark uses macOS /usr/bin/time -l for renderer RSS")
    if args.repeats < 1:
        parser.error("--repeats must be positive")

    tools = tools_on_path()
    output = args.output.resolve()
    output.mkdir(mode=0o700)
    shim = output / "shim"
    shim.mkdir()
    shutil.copyfile(ROOT / "tests/support/renderer_benchmark_shim.sh", shim / "pdftoppm")
    (shim / "pdftoppm").chmod(0o700)

    build = output / "fixture"
    build.mkdir()
    binary = build_fixture_runner(build, target=args.target.resolve() if args.target else None)
    manifest = {
        "git_sha": command_output("git", "-C", ROOT, "rev-parse", "HEAD"),
        "fixture_sha256": digest(binary),
        "platform": command_output("uname", "-srm"),
        "cpu": command_output("sysctl", "-n", "machdep.cpu.brand_string"),
        "versions": {name: command_output(path, "-v").splitlines()[0] for name, path in tools.items()},
        "transport": "Dactyl release through a Kitty-protocol PTY using Herdr placements (14x24 px/cell)",
        "viewports_rows_columns": [WIDE, COMPACT],
        "cache": "PDF on disk and OS cache warm; fresh reader and raster cache per trial",
        "repeats_per_paper_and_engine": args.repeats,
        "papers": [
            {"path": str(pdf.resolve()), "bytes": pdf.stat().st_size, "sha256": digest(pdf)}
            for pdf in args.pdf
        ],
    }
    (output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")

    for index, source in enumerate(args.pdf, start=1):
        pdf = source.resolve(strict=True)
        paper = output / f"{index}-{pdf.stem}"
        paper.mkdir()
        (paper / "pdfinfo.txt").write_text(command_output(tools["pdfinfo"], pdf) + "\n")
        print(f"\n{pdf.name} ({pdf.stat().st_size} bytes, SHA-256 {digest(pdf)})", flush=True)
        commands = measure_commands(pdf, tools, paper, args.repeats)
        (paper / "commands.json").write_text(json.dumps(commands, indent=2) + "\n")
        report(commands)

        reader_results = []
        for trial in range(args.repeats):
            order = ENGINES if trial % 2 == 0 else ENGINES[::-1]
            for engine in order:
                session = paper / f"{trial + 1}-{engine}"
                records, requests = measure_reader(binary, pdf, tools, shim, session, engine)
                reader_results.extend(dict(record, engine=engine, trial=trial) for record in records)
                results = {"frames": records, "rasters": requests}
                (session / "results.json").write_text(json.dumps(results, indent=2) + "\n")

        report(reader_results)


if __name__ == "__main__":
    main()
