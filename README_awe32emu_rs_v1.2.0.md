# awe32emu_rs v1.2.0

A Rust + FLTK port of **AWE32Emu**, an emulator of the Sound Blaster AWE32's
music synthesis: the **EMU8000** chip together with the logic of Creative's
DOS (`SBAWE32.MDI`), SDK and Windows 95 (`SBAWE.VXD`) drivers. It plays
`.mid` / `.xmi` music the way the real card did. Output is live through
cpal, or rendered to a 16-bit stereo 44.1 kHz WAV.

* **Bit-exact with the C++ original.** On the parity suite, every WAV, port
  trace, DRAM image, note dump and SF2 export is byte-identical to the
  reference build of AWE32Emu (`tools/parity.sh`: 44/44).
* **Small.** It depends only on `fltk` (GUI) and `cpal` (audio), and both
  are optional features. It contains no `unsafe` code (`#![forbid(unsafe_code)]`).
* **Hardened parsers.** SF1/SF2/MDI, SMF and XMI parsing is bounds-checked
  and has size caps. Parsers and the full synth were mutation-fuzzed
  (about 52,000 cases) and rendered in a debug build with overflow checks
  on.

## The GUI

![awe32emu_rs, dark theme](docs/gui_dark.png)

Start it with no arguments. The header names the next step (Wave ROM, bank,
song, play) and offers it as a button. Drop files onto the window, press Space
to play, and see **Help > Setup guide** (F1). A light theme is under **View**.

![awe32emu_rs, light theme](docs/gui_light.png)

## Build

| target | command |
|---|---|
| Linux (GUI + audio) | `./build_linux.sh` |
| Linux headless CLI | `./build_linux.sh --no-default-features` |
| Windows, cross from Linux | `./build_windows.sh` (mingw-w64, static `.exe`; FLTK built from source via the `fltk-gui` feature) |
| Windows, native MSVC | `build_windows.bat` |

Requirements: Rust 1.80 or later, a C/C++ compiler and CMake (FLTK is built
from bundled sources). The GUI on Linux also needs the X11/Xft/Pango
development headers. Live audio on Linux needs `libasound2-dev`.
`build_linux.sh` lists the Debian/Ubuntu packages.

## Quick start

```sh
# GUI (also starts when run with no arguments)
./awe32emu_rs_v1.2.0 --gui

# render a DOS game tune with the game's driver family and bank
./awe32emu_rs_v1.2.0 song.xmi --rom awe32.raw --sf SBAWE32.MDI --sf BULLFROG.SBK \
    --driver dos --conf game.conf --wav out.wav

# play a General MIDI file live through the Windows 95 driver logic
./awe32emu_rs_v1.2.0 song.mid --rom awe32.raw --rombank 1mgm.sf2 --driver win95
```

The full option reference is in
[USAGE_awe32emu_rs_v1.2.0.md](USAGE_awe32emu_rs_v1.2.0.md).

## Data you supply

Creative's wave ROM (`--rom`, a 1 MB dump of the card) and its banks
(`SBAWE32.MDI`, `.SBK`, `1mgm.sf2`) are **not included**, and the tests
never use them. `tools/gen_fixtures.py` writes a synthetic ROM, banks and
songs for testing.

### Only beeps? Add a bank

The wave ROM holds raw samples only. A **bank** says which instrument
lives where, and with a ROM alone every note plays a built-in test sine.
For General MIDI, load one of these:

* `SYNTHGM.SBK` from the AWE32 driver disk: GUI **Add...**, CLI `--sf SYNTHGM.SBK`.
* `1mgm.sf2`, a description of the ROM: GUI **Add...** (detected automatically), CLI `--rombank 1mgm.sf2`.
* For DOS game music, `SBAWE32.MDI` with driver **dos**.

From v1.0.1 the log warns about this, and the GUI asks before playing.

## Architecture

```
main.rs     CLI (option-compatible with AWE32Emu) / GUI launcher, changelog
gui.rs      FLTK window; one worker thread, messages over an fltk channel
widgets.rs  flat themed buttons, channel pads and timeline
engine.rs   session set-up in the exact C++ order, WAV/replay/export, conf
midi.rs     SMF + XMI loaders, frame-accurate sequencer
synth.rs    driver layer: voice allocation and register sequences (dos/sdk/win95)
soundfont.rs SF1/SF2/MDI loader, generator -> EMU8000 register conversion
sfexport.rs  export of the loaded banks (ROM included) as one SF2
core.rs     driver-side port I/O, register mirror, trace writer
chip.rs     EMU8000 core (port of 86Box snd_emu8k.c + AWE32Emu corrections)
tables.rs   driver curves and init arrays (generated from the C++ headers)
audio.rs    cpal output with a bounded queue, linear resampling fallback
```

## Differences from the C++ AWE32Emu

* **Only the 86Box chip core is ported.** The C++ program's older float
  core (`--chip ours`) is not. Its tuning options (`--interp`, `--reverb`,
  `--filter-*`, …) are accepted and ignored with a warning.
* **No `--rom`.** The C++ program falls back to its own float core in this
  case. This port runs the 86Box core with an empty ROM, so RAM banks play
  but ROM samples are silent. A warning is printed.
* **Win95 driver, partial bank 0 / program 0.** When no loaded bank covers
  bank 0 / program 0 completely, the Win95 driver may use substitute
  voices. Both programs render them through the 86Box chip. The C++
  program's float core only tracks voice state there, and this port
  tracks it from the register writes instead.
* **Live output.** Live output goes through cpal: WASAPI on Windows, ALSA
  on Linux, CoreAudio on macOS. `--audio null` plays in real time with no
  sound. The RtAudio, winmm and BASS back ends are not ported.

## License

GPL-2.0-or-later (see `COPYING`). The EMU8000 core is derived from 86Box
`snd_emu8k.c`, which is GPL-2.0-or-later. The driver layer, loaders and
tools are ported from AWE32Emu by turican0
(<https://github.com/turican0/AWE32Emu>). Upstream states the licence of
those parts as "to be decided". Clear redistribution with the upstream
author before publishing binaries or source of this port.

See [CHANGELOG.md](CHANGELOG.md), which is also printed by `--changelog`.
