[private]
default:
    @just --list

# Start Dactyl with the normal local profile.
[group('Development')]
run:
    cargo run --locked --bin dactyl

# Format Rust sources.
[group('Development')]
fmt:
    cargo fmt --all

# Check the app and test targets, including project questions.
[group('Quality')]
check:
    cargo check --locked --all-targets --all-features

# Lint the app and test targets.
[group('Quality')]
lint:
    cargo clippy --locked --all-targets --all-features

# Check for unused Rust dependencies with cargo-machete.
[group('Quality')]
machete:
    cargo machete

# Test both the default app and the build with project questions.
[group('Verification')]
test:
    cargo test --locked
    cargo test --locked --all-features

# Check formatting without rewriting files, then check, lint and test.
[group('Verification')]
ci: fmt-check check lint test

[private]
fmt-check:
    cargo fmt --all -- --check

# Check native PDF pixels from a clean commit on macOS (see script --help).
[group('Verification')]
test-pdf ghostty_kit evidence:
    python3 -B tests/pdf_pixel_smoke.py \
        --candidate-checkout . \
        --sha "$(git rev-parse HEAD)" \
        --ghostty-kit {{quote(ghostty_kit)}} \
        --evidence {{quote(evidence)}}
