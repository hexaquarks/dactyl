[private]
default:
    @just --list

# Start Dactyl with the normal local profile.
run:
    cargo run --locked --bin dactyl

# Check the app and test targets, including project questions.
check:
    cargo check --locked --all-targets --all-features

# Test both the default app and the build with project questions.
test:
    cargo test --locked
    cargo test --locked --all-features

# Format Rust sources.
fmt:
    cargo fmt --all

# Lint the app and test targets.
lint:
    cargo clippy --locked --all-targets --all-features

# Check formatting without rewriting files, then check, lint and test.
ci: fmt-check check lint test

[private]
fmt-check:
    cargo fmt --all -- --check

# Check native PDF pixels from a clean commit on macOS (see script --help).
test-pdf ghostty_kit evidence:
    python3 -B tests/pdf_pixel_smoke.py \
        --candidate-checkout . \
        --sha "$(git rev-parse HEAD)" \
        --ghostty-kit {{quote(ghostty_kit)}} \
        --evidence {{quote(evidence)}}
