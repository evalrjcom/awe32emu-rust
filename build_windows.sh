#!/bin/sh
# awe32emu_rs v1.0.1 — Windows x86_64 cross-build from Linux (mingw-w64)
# Needs: apt install mingw-w64 cmake (posix-thread compilers selected) ; rustup target add x86_64-pc-windows-gnu
# Result: awe32emu_rs_v1.0.1.exe (static, no extra DLLs; audio via WASAPI)
set -eu
cd "$(dirname "$0")"
rustup target add x86_64-pc-windows-gnu
# FLTK is compiled from source here: the prebuilt mingw FLTK libs target UCRT
# and fail to link against the distro (msvcrt) mingw-w64 runtime (stat64).
cargo build --release --locked --target x86_64-pc-windows-gnu \
    --no-default-features --features fltk-gui,audio "$@"
cp "${CARGO_TARGET_DIR:-target}/x86_64-pc-windows-gnu/release/awe32emu_rs.exe" ./awe32emu_rs_v1.0.1.exe
echo "built ./awe32emu_rs_v1.0.1.exe"
