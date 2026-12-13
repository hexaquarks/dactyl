---
name: pdf-performance
description: Measure Dactyl PDF open, page turn, scroll, and resize performance when changing rendering, extraction, prefetch, or caching.
---

# PDF performance

Compare the baseline and candidate in release mode on the same image-capable terminal, PDF, viewport and input sequence. Use a local, representative multi-page PDF and explicitly isolate the library and PDF data in a temporary profile.

Run focused regressions from the repository root with Python 3, Rust/Cargo, cached Cargo dependencies and both MuPDF (`mutool`) and Poppler (`pdfinfo` and `pdftotext`) on PATH.

```sh
python3 -B tests/pdf_terminal.py \
    test_native_seam_contains_both_image_only_pages \
    test_wheel_burst_reverses_across_the_seam_before_the_next_key \
    test_resume_tracks_the_presented_page_during_a_pending_turn
```

Look for a `passed` line for each requested test. For a real-terminal run, use `build_fixture_runner` from `tests/pdf_terminal.py` with a fresh temporary build directory. Seed the temporary profile with its `create_profile` helper, passing an absolute local PDF path as `source` if using your own paper. Launch the returned executable in the terminal with the profile directory as its sole argument. The runner opens the profile's `library` and `pdf` directories explicitly.

Measure input to first visible page on a fresh process with the PDF already on disk. Record disk cache and in-process raster cache state. In the same session, time forward and backward page turns, warm revisits, repeated resize and cached scrolling. Drive Down and Up and the mouse wheel across page boundaries in both directions. Check that both page fragments are visible at the boundary, the current page and saved reading position follow the view, and rapid reversal and resize avoid blank frames.

Record PDF size and page count, terminal and dimensions, build and cache state, sample count and latency spread. Report text extraction, rasterization and input-to-visible-frame time separately when measured. Check raster calls, cache hits and process memory over repeated navigation. Use the PTY assertions to diagnose regressions and time visible frames in the terminal itself. Repeat the same workload after changing what is cached.
