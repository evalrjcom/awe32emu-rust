awe32emu_rs changelog
=====================
v1.0.0 (2026-11-29)
  - Initial Rust + FLTK port of AWE32Emu (C++), GPL-2.0-or-later.
  - 86Box snd_emu8k.c chip core ported to safe Rust (Chamberlin filter,
    4-point B-spline resampler, fitted reverb, chorus, INIT3/4 equaliser),
    bit-exact against the C++ reference build on the parity suite.
  - Driver layer: DOS MDI, AWE32 SDK and Win95 VxD voice allocation and
    register sequences; SF1/SF2/SBK/MDI banks; SF2 export.
  - SMF + XMI loaders with bounds-checked parsing and size caps.
  - CLI: --rom --rombank --sf[@N] --wav --audio --driver --ram --conf
    --master-volume --tracks --trace --replay --dump-notes --debug-voices
    --export-sf2 --version --changelog --gui.
  - FLTK GUI: song/ROM/bank pickers, driver, RAM, master volume, channel
    mask, play/stop, render to WAV, SF2 export, progress and log.
  - Live audio through cpal (resamples if the device lacks 44.1 kHz).
  - Not ported: the C++ 'ours' float chip core (--chip ours and its tuning
    options are accepted and ignored with a warning).
