set shell := ["bash", "-euo", "pipefail", "-c"]

host := env("HOST", "0.0.0.0")
dev2_host := env("DEV2_HOST", "192.168.4.2")
port := env("PORT", "8787")
archify := env("ARCHIFY", home_directory() / ".claude/skills/archify")

# List available workflows
[private]
default:
    @just --list

# Build the debug binary
build:
    cargo build

# Run all tests
test:
    cargo test

# Run Clippy with warnings as errors
lint:
    cargo clippy --all-targets --all-features -- -D warnings

# Check formatting, lints, and tests
check:
    cargo fmt -- --check
    cargo clippy --all-targets --all-features -- -D warnings
    cargo test

# Format Rust sources
fmt:
    cargo fmt

# Build an optimized release binary
release:
    cargo build --release

# Install work-tracker for the current user
install:
    cargo install --path . --locked

# Uninstall work-tracker for the current user
uninstall:
    cargo uninstall work-tracker

# Run the read-only dashboard on all interfaces, reachable at the dev2 IP
serve bind=(host + ":" + port):
    cargo run -- serve --bind {{bind}} --allow-host {{dev2_host}}

# Run the read-only dashboard on the dev2 IP only
serve-dev2:
    cargo run -- serve --bind {{dev2_host}}:{{port}} --allow-host {{dev2_host}}

# Regenerate the README how-it-works SVGs with Archify
readme-diagrams:
    ARCHIFY={{archify}} utils/readme-diagrams.sh

# Remove Cargo build artifacts
clean:
    cargo clean
