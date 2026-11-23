#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
# Build temporaries must not consume the host's RAM-backed /tmp.
if [[ -z "${TMPDIR:-}" || "$TMPDIR" == /tmp ]]; then
  export TMPDIR="$PWD/artifacts/tmp"
fi
mkdir -p "$TMPDIR"
# Also works when an editor prepends an older toolchain's bin directory to PATH.
toolchain=$(sed -n 's/^channel = "\([^"]*\)"/\1/p' rust-toolchain.toml)
export RUSTC="$(rustup which --toolchain "$toolchain" rustc)"
export RUSTDOC="$(rustup which --toolchain "$toolchain" rustdoc)"
export PATH="$(dirname "$RUSTC"):$PATH"
# Cache compiled third-party crates across profiles/clean builds (skipped if absent).
if [[ -z "${RUSTC_WRAPPER:-}" ]] && command -v sccache >/dev/null; then
  export RUSTC_WRAPPER=sccache
fi
exec rustup run "$toolchain" cargo "$@"
