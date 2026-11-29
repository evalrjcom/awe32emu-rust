#!/bin/sh
# awe32emu_rs v1.0.0 — Linux build (GUI + live audio by default)
# Needs: Rust >= 1.80, a C/C++ toolchain, cmake, and for live audio the ALSA
# headers (Debian/Ubuntu: apt install build-essential cmake libasound2-dev
#  libx11-dev libxext-dev libxft-dev libxinerama-dev libxcursor-dev
#  libxrender-dev libxfixes-dev libpango1.0-dev libgl1-mesa-dev).
# Headless CLI-only build:  ./build_linux.sh --no-default-features
set -eu
cd "$(dirname "$0")"
cargo build --release --locked "$@"
cp "${CARGO_TARGET_DIR:-target}/release/awe32emu_rs" ./awe32emu_rs_v1.0.0
echo "built ./awe32emu_rs_v1.0.0"
