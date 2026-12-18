[private]
default:
    @just --list

# Start Didakt with the normal local profile.
[group('Development')]
run:
    cargo run --locked --bin didakt

# Generate the offline subject catalog and standalone HTML review.
[group('Development')]
taxonomy:
    mkdir -p tools/taxonomy/output
    python3 -B tools/taxonomy/catalog.py tools/taxonomy/output/catalog.json \
        --html tools/taxonomy/output/Didakt-Unified-Tree.html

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

# Run offline release tests with two threads only for isolated arXiv fixtures.
[group('Verification')]
test-release:
    #!/usr/bin/env bash
    set -eu

    # Each fixture has its own loopback server and rate limit. New tests stay serial.
    prefix=arxiv::client::tests
    parallel_tests=(
        "$prefix::a_failed_announcements_request_keeps_both_upstream_errors_visible"
        "$prefix::a_forbidden_search_or_date_filter_keeps_the_search_error"
        "$prefix::compact_discover_retries_a_failed_http_request_with_the_same_query"
        "$prefix::empty_ranked_joins_distinguish_a_topic_without_scores_from_a_topic_without_papers"
        "$prefix::inbox_tests::daily_announcements_reach_the_inbox_with_observation_time_and_limited_coverage"
        "$prefix::monthly_votes_and_weekly_votes_per_day_reorder_versioned_atom_results"
        "$prefix::recent_audio_recovers_from_the_live_forbidden_response"
    )

    exclusions=()
    for name in "${parallel_tests[@]}"; do
        exclusions+=(--skip "$name")
    done

    # Finish both groups even on failure, preserving the first failing Cargo status.
    release=(cargo test --release --locked --offline --jobs 2 --no-fail-fast)
    serial_status=0
    "${release[@]}" -- --test-threads=1 --exact "${exclusions[@]}" || serial_status=$?

    parallel_status=0
    "${release[@]}" -- --test-threads=2 --exact "${parallel_tests[@]}" || parallel_status=$?

    if (( serial_status != 0 )); then
        exit "$serial_status"
    fi

    exit "$parallel_status"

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
