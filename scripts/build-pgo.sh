#!/usr/bin/env bash
# Profile-guided release build of `aero` and `aero-speedometer`.
#
# SpiderMonkey is built from source with clang and both it (C++) and Aero
# (Rust) are optimized with profiles from running the Speedometer 3.1 suites.
# Two training passes, each profile merged by its own compiler's
# llvm-profdata (rustc's and clang's LLVM versions may differ; instrumenting
# both languages in one binary also crashes at startup).
#
# usage: scripts/build-pgo.sh [STEP...]   steps: cxx-gen cxx-train rust-gen rust-train use
#   (default: all, in order). Output: target/pgo/use/x86_64-unknown-linux-gnu/release/
# Env: CORPUS (Speedometer 3.1 checkout, default ~/.local/share/aero-corpus/speedometer-3.1).
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
P=$root/target/pgo
target=x86_64-unknown-linux-gnu
corpus=${CORPUS:-$HOME/.local/share/aero-corpus/speedometer-3.1}
steps=("$@")
[[ ${#steps[@]} -eq 0 ]] && steps=(cxx-gen cxx-train rust-gen rust-train use)

toolchain=$(sed -n 's/^channel = "\([^"]*\)"/\1/p' rust-toolchain.toml)
rust_profdata="$(dirname "$(rustup which --toolchain "$toolchain" rustc)")/../lib/rustlib/$target/bin/llvm-profdata"
[[ -x $rust_profdata ]] || { echo "needs the llvm-tools rustup component" >&2; exit 1; }

export MOZJS_FROM_SOURCE=1 CC=clang CXX=clang++
cxx_use="-fprofile-use=$P/cxx.profdata -Wno-profile-instr-unprofiled -Wno-profile-instr-out-of-date -Wno-backend-plugin"

build() { # DIR
  CARGO_TARGET_DIR=$P/$1 bash scripts/cargo.sh build --release --target $target \
    -p aero --bin aero --bin aero-speedometer --features desktop,script
}
train() { # DIR RAW
  rm -rf "${P:?}/$2"
  BIN=$P/$1/$target/release/aero-speedometer CORPUS=$corpus \
    scripts/speedometer-suites.sh "$P/train-$1" | tee "$P/train-$1.txt"
  if grep -q FAILED "$P/train-$1.txt"; then echo "training run failed" >&2; exit 1; fi
}

for step in "${steps[@]}"; do
  case $step in
    cxx-gen)
      rt=$(clang --print-file-name=libclang_rt.profile.a)
      CFLAGS="-fprofile-generate=$P/raw-cxx" CXXFLAGS="-fprofile-generate=$P/raw-cxx" \
        RUSTFLAGS="-C linker=clang -C link-arg=-Wl,-u,__llvm_profile_runtime -C link-arg=$rt -C link-arg=-lc" \
        build gen-cxx ;;
    cxx-train)
      train gen-cxx raw-cxx
      llvm-profdata merge -o "$P/cxx.profdata" "$P"/raw-cxx/*.profraw ;;
    rust-gen)
      CFLAGS="$cxx_use" CXXFLAGS="$cxx_use" RUSTFLAGS="-Cprofile-generate=$P/raw-rust" build gen-rust ;;
    rust-train)
      train gen-rust raw-rust
      "$rust_profdata" merge -o "$P/rust.profdata" "$P"/raw-rust/*.profraw ;;
    use)
      CFLAGS="$cxx_use" CXXFLAGS="$cxx_use" RUSTFLAGS="-Cprofile-use=$P/rust.profdata" build use
      echo "built: $P/use/$target/release/{aero,aero-speedometer}" ;;
    *) echo "unknown step $step" >&2; exit 1 ;;
  esac
done
