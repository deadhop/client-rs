# deadhop-client for Rust. `just check` is what CI runs.

default:
    @just --list

# rustfmt, clippy (warnings are errors), tests, docs, packaging dry run
check:
    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
    cargo publish --dry-run --allow-dirty

# Unit and integration tests only
test:
    cargo test

# End to end against a running service (see tests/e2e.rs for the variables)
e2e:
    cargo test --test e2e -- --nocapture

# The prose gate CI runs (needs qc: cargo install --locked --git https://github.com/deadhop/qc --tag v0.1.0)
prose:
    qc prose
