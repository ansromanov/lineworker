default:
    @just --list

# The full local gate; CI runs the same checks.
check: fmt-check file-size lint test tests-changed

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

# Production files stay at or below 800 lines (the baseline can only shrink).
file-size:
    python3 scripts/check-file-size.py

lint:
    cargo clippy --all-targets --locked -- -D warnings

test:
    cargo test --locked

# Fast deterministic gate for local iteration.
fast-test:
    cargo test --locked

# a change to production code comes with a test (see AGENTS.md)
tests-changed base="origin/main":
    python3 scripts/require-tests.py {{base}}
