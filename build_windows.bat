@echo off
rem awe32emu_rs v1.0.0 - native Windows build (MSVC toolchain + CMake on PATH)
cargo build --release --locked || exit /b 1
copy /Y target\release\awe32emu_rs.exe awe32emu_rs_v1.0.0.exe
echo built awe32emu_rs_v1.0.0.exe
