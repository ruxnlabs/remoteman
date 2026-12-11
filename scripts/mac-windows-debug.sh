#!/usr/bin/env bash
# Check the Windows crates and link the host, Win32 viewer and both GPUI apps.
set -euo pipefail

cd "$(dirname "$0")/.."
target=x86_64-pc-windows-msvc
cache=${XWIN_CACHE_DIR:-"$HOME/Library/Caches/cargo-xwin"}
sdk="$cache/xwin"
llvm=${LLVM_PREFIX:-$(brew --prefix llvm)}
lld=${LLD_PREFIX:-$(brew --prefix lld)}
rustc=$(rustup which --toolchain stable rustc)
export PATH="$(dirname "$rustc"):$llvm/bin:$lld/bin:$PATH"

: "${FFMPEG_DIR:?Set FFMPEG_DIR to the extracted FFmpeg 9 Win64 shared development kit}"
export FFMPEG_DIR="$(cd "$FFMPEG_DIR" && pwd)"
export LIBCLANG_PATH="$llvm/lib"
export CMAKE_TOOLCHAIN_FILE_x86_64_pc_windows_msvc="$cache/cmake/clang-cl/$target-toolchain.cmake"
for input in "$CMAKE_TOOLCHAIN_FILE_x86_64_pc_windows_msvc" "$sdk/sdk/include/ucrt/stdio.h" \
    "$FFMPEG_DIR/include/libavcodec/avcodec.h" "$FFMPEG_DIR/lib/avcodec.lib" "$FFMPEG_DIR/lib/avutil.lib"; do
    [[ -r "$input" ]] || { echo "Missing build input: $input" >&2; exit 1; }
done
for tool in clang-cl lld-link llvm-lib llvm-rc cmake ninja python3; do
    command -v "$tool" >/dev/null || { echo "Missing tool: $tool" >&2; exit 1; }
done

export CMAKE_GENERATOR_x86_64_pc_windows_msvc=Ninja
export CC_x86_64_pc_windows_msvc=clang-cl
export CXX_x86_64_pc_windows_msvc=clang-cl
export AR_x86_64_pc_windows_msvc=llvm-lib
export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=lld-link
export CC_SHELL_ESCAPED_FLAGS=1
cflags="--target=$target"
bindgen="--target=$target"
for include in "$sdk/crt/include" "$sdk/sdk/include/"{ucrt,shared,um,winrt}; do
    cflags+=" /imsvc \"$include\""
    bindgen+=" -isystem \"$include\""
done
export CFLAGS_x86_64_pc_windows_msvc="$cflags"
export CXXFLAGS_x86_64_pc_windows_msvc="$cflags"
export BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_msvc="$bindgen"
export LIB="$sdk/crt/lib/x86_64;$sdk/sdk/lib/ucrt/x86_64;$sdk/sdk/lib/um/x86_64"
common=(--locked --target "$target")
packages=(-p remoteman-audio)
for manifest in crates/*-windows/Cargo.toml; do
    dir=${manifest%/*}
    packages+=(-p "${dir##*/}")
done
GPUI_SHADERS_DIR=$(python3 scripts/mac-windows-shaders.py "$target")
export GPUI_SHADERS_DIR
printf 'GPUI shaders: %s\n' "$GPUI_SHADERS_DIR"
cargo check "${common[@]}" "${packages[@]}"
cargo build "${common[@]}" -p remoteman-host-windows -p remoteman-viewer-windows \
    -p remoteman-host-app-windows -p remoteman-viewer-app-windows --bins
