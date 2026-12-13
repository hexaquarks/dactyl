---
name: release-verification
description: Verify an exact Dactyl release candidate with Rust checks and native PDF pixels in Saved papers, Browse, and the reader.
---

# Release verification

Use a clean checkout of the exact candidate. Record its full commit SHA and run the formatting check, strict lint and release tests from that checkout.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --release
cargo test --locked --release --all-features
```

Run the native pixel smoke from the same checkout on macOS. It needs Python 3.11+, MuPDF tools, Poppler (including `pdfseparate`), FFmpeg, the Xcode command-line tools, cached Cargo dependencies, Ghostty resources and the Ghostty 1.3.1 macOS SDK slice containing `Headers` and `libghostty.a`. Set `ghostty_kit` to that slice and `evidence_dir` to a path the runner can create. See `--help` for a resources override or pinned binaries with SHA-256 digests.

```sh
python3 -B tests/pdf_pixel_smoke.py \
    --candidate-checkout . \
    --sha "$(git rev-parse HEAD)" \
    --ghostty-kit "$ghostty_kit" \
    --evidence "$evidence_dir"
```

The windowless runner creates isolated profile and PDF data and uses a bundled PDF with distinct colored contours on each page. The production build checks Saved covers, reader page turns, and the redraw when returning to Saved. The same-revision offline fixture runner checks Browse selection changes and the return from the reader. Inspect the PNGs at normal size for the actual contours in those surfaces, including the restored covers. Keep the captures and logs with the candidate SHA. If native prerequisites are missing, report the pixel check as pending. Inspect any candidate demo at normal playback size and confirm that the action and rendered result are visible.
