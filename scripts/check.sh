#!/usr/bin/env bash
set -euo pipefail
# The checks every change must pass: formatting, clippy without warnings,
# and the tests of every crate. CI runs the same script.
cd "$(dirname "$0")/.."
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
