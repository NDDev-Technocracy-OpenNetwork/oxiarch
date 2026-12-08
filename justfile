set shell := ["bash", "-euo", "pipefail", "-c"]

# List available commands.
default:
    @just --list

# Fetch the pinned crate dependencies.
setup:
    cargo fetch --locked

# Check formatting, dependency policy and unused dependencies.
check:
    just --fmt --check
    cargo fmt --check
    cargo deny check
    cargo shear

# Apply formatting to the recipe file and Rust source.
fix:
    just --fmt
    cargo fmt

# Lint and test the CLI and the library without default features.
test:
    cargo clippy --locked --all-targets --all-features -- -D warnings
    cargo clippy --locked --all-targets --no-default-features -- -D warnings
    cargo nextest run --locked --all-features
    cargo nextest run --locked --no-default-features
    cargo test --locked --doc --all-features

# Build both release binaries and the library.
build:
    cargo build --locked --release --all-features

# Run the full check, including documentation and package contents.
verify: check test build
    RUSTDOCFLAGS="--cfg docsrs -D warnings" cargo doc --locked --no-deps --all-features
    cargo package --locked --allow-dirty --list
