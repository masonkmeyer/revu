#!/usr/bin/env bash
# Build revu from this checkout and install the `revu` binary (CLI + viewer) into Cargo's bin dir.
# Extra arguments pass through to `cargo install`.
set -euo pipefail

cd "$(dirname "$0")"

command -v cargo >/dev/null || { echo "cargo not found: install Rust from https://rustup.rs" >&2; exit 1; }

if [[ "$(uname)" == Darwin && ! -d /Applications/Xcode.app ]]; then
  echo "warning: GPUI needs full Xcode.app; the build may fail at link time (see README, Build notes)." >&2
fi

cargo install --locked --force --path crates/revu-cli "$@"

echo "Installed: $(command -v revu || echo "revu (add ~/.cargo/bin to your PATH)")"
