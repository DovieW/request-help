#!/usr/bin/env bash
# Cross-build the unsigned Windows family release with a POSIX-thread MinGW toolchain.
set -euo pipefail
: "${REQUEST_HELP_ORIGIN:?Set the public HTTPS origin without a trailing slash}"
: "${REQUEST_HELP_AGENT_SHA256:?Set the reviewed MeshService64.exe SHA-256}"
[[ "$REQUEST_HELP_ORIGIN" =~ ^https://[a-z0-9.-]+$ ]] || { echo "Expected an HTTPS origin" >&2; exit 2; }
[[ "$REQUEST_HELP_AGENT_SHA256" =~ ^[0-9a-f]{64}$ ]] || { echo "Expected a lowercase SHA-256" >&2; exit 2; }
umask 077
unset REQUEST_HELP_UPDATE_KEY
packaging=$(cd "$(dirname "$0")" && pwd)
target=x86_64-pc-windows-gnu
triplet=x86_64-w64-mingw32
cc=$(command -v "$triplet-gcc-posix")
cxx=$(command -v "$triplet-g++-posix")
export CC_x86_64_pc_windows_gnu="$cc" CXX_x86_64_pc_windows_gnu="$cxx"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="$cc"
target_dir=${CARGO_TARGET_DIR:-"$packaging/../target"}
mkdir -p "$target_dir"
target_dir=$(cd "$target_dir" && pwd)
export CARGO_TARGET_DIR="$target_dir"
output=${1:-"$target_dir/windows-package"}
mkdir -p "$output" "$target_dir/mingw-static"
output=$(cd "$output" && pwd)
include=$("$cc" -print-file-name=include)
prefix=$(dirname "$(dirname "$cc")")
export BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_gnu="-isystem $include -isystem $prefix/$triplet/include"
# libui requests libstdc++ by name. Prefer the static archives over DLL import
# libraries without modifying any files in the system toolchain.
for library in libstdc++.a libwinpthread.a; do
  archive=$("$cxx" -print-file-name="$library")
  test -f "$archive"
  ln -sf "$archive" "$target_dir/mingw-static/$library"
done
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-Lnative=$target_dir/mingw-static -C link-arg=-static"
args=(--release --locked --manifest-path "$packaging/../Cargo.toml" --target "$target")
cargo build "${args[@]}"
cargo test --no-run "${args[@]}"
binary="$target_dir/$target/release/request-help.exe"
imports=$("$triplet-objdump" -p "$binary" | awk '/DLL Name:/ {print $3}')
if grep -Eiq '^lib(stdc\+\+|winpthread|gcc)' <<< "$imports"; then
  echo "Unexpected MinGW runtime dependency. Check the linker search path." >&2
  exit 1
fi
cd "$output"
cp "$binary" request-help.exe
makensis -V2 -NOCD "-DAPP_BINARY=$binary" "$packaging/windows.nsi"
sha256sum request-help.exe Request-Help-Windows-x64.exe
