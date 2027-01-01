#!/usr/bin/env bash
# Run from the repository root with the wheel installed in the active environment.
set -euo pipefail
export CARGO_TARGET_DIR="$PWD/target"
export RUST_DASHBOARD="$CARGO_TARGET_DIR/debug/receiver-dashboard"
export RUST_MEDIA="$CARGO_TARGET_DIR/debug/receiver-example"
manifest=cast/examples/Cargo.toml
cargo build --manifest-path "$manifest" --locked
cp "$RUST_MEDIA" "$RUST_DASHBOARD"
cargo build --manifest-path "$manifest" --locked --features media
root=$PWD
cd "${TMPDIR:-/tmp}"
python "$root/cast/tests/consumer.py" -v
