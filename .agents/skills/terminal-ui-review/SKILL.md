---
name: terminal-ui-review
description: Review Dactyl terminal UI changes with keyboard scenarios and rendered captures at wide and compact sizes.
---

# Terminal UI review

From the repository root, run the wide and compact shortcut-help regression with Rust/Cargo.

```sh
cargo test --locked --release --test workspace_shell \
    status_bar_opens_keybindings_directly_in_wide_and_compact_terminals
```

Exercise the changed flow in the actual terminal at wide and compact sizes, for example 120×28 and 58×18 cells. With Python 3, cached Cargo dependencies and both MuPDF tools and Poppler on PATH, use `build_fixture_runner` and `create_profile` from `tests/pdf_terminal.py` to build the fixture executable and seed a temporary profile. Run that executable in the terminal with the profile directory as its sole argument so it uses the isolated `library` and `pdf` paths.

Capture the affected screen before activation and after the visible result. Use the app's displayed bindings and complete the flow by keyboard. Check that every action can receive visible focus, Enter activates the focused action where appropriate, Escape restores the expected pane and selection, and focused items stay visible as lists scroll.

Inspect the rendered captures at normal viewing size for clipped content, heading spacing, icon width, contrast and alignment. Check that modal backdrops dim visible underlying content once and keep the active dialog at full contrast. For screens with native PDF graphics, inspect rendered pixels, including restoration after dismissing a modal. Use the native pixel runner in `tests/pdf_pixel_smoke.py` for its supported Saved, Browse and reader flows.
