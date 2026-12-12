---
name: terminal-ui-review
description: Review Dactyl terminal UI changes with keyboard scenarios and rendered captures at wide and compact sizes.
---

# Terminal UI review

For a keyboard baseline, run from the repository root with Python 3, tmux, Rust/Cargo, cached Cargo dependencies and Poppler on PATH. Set `evidence_dir` to a new temporary directory for the captures.

```sh
python3 -B tests/vim_navigation_terminal.py --captures "$evidence_dir"
```

The script uses detached tmux, an offline Browse feed, and explicit temporary library and PDF directories. It checks workspace navigation, reader page turns, selectors, text entry and shortcut help at 120×28 and 58×18 cells. Use its ANSI captures to inspect focus and layout during those flows.

Exercise the changed flow in the actual terminal at wide and compact sizes, including a short viewport. Use `build_fixture_runner` and `create_profile` from `tests/pdf_terminal.py` to build the fixture executable and seed a temporary profile. Run that executable in the terminal with the profile directory as its sole argument so it uses the isolated `library` and `pdf` paths.

Capture the affected screen before activation and after the visible result. Use the app's displayed bindings and complete the flow by keyboard. Check that every action can receive visible focus, Enter activates the focused action where appropriate, Escape restores the expected pane and selection, and focused items stay visible as lists scroll.

Inspect the rendered captures at normal viewing size for clipped content, heading spacing, icon width, contrast and alignment. Check that modal backdrops dim visible underlying content once and keep the active dialog at full contrast. For screens with native PDF graphics, inspect rendered pixels, including restoration after dismissing a modal. Use the native pixel runner in `tests/pdf_pixel_smoke.py` for its supported Saved, Browse and reader flows.
