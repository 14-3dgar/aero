#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
# Also works when an editor prepends an older toolchain's bin directory to PATH.
toolchain=$(sed -n 's/^channel = "\([^"]*\)"/\1/p' rust-toolchain.toml)
export RUSTC="$(rustup which --toolchain "$toolchain" rustc)"
export RUSTDOC="$(rustup which --toolchain "$toolchain" rustdoc)"
export PATH="$(dirname "$RUSTC"):$PATH"
exec rustup run "$toolchain" cargo "$@"
