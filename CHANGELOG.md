awe32emu_rs changelog
=====================
v1.2.0 (2026-12-21)
  Professional GUI pass (engine and audio output unchanged; parity 44/44).
  - Flat dark and light themes with rounded panels, custom buttons with
    hover, pressed, disabled and keyboard-focus states.
  - Two columns: files and sound banks on the left, output settings and a
    2 x 8 channel pad on the right; fixed transport bar with a timeline.
  - Status header names the next step and offers it as one button
    (Open Wave ROM, Add bank, Open song, Play, Stop).
  - Bank list with columns; Remove / Move enabled only when they apply;
    empty-list hint.
  - Activity log can be hidden (Ctrl+L, remembered) and copied; it reopens
    by itself when a job fails.
  - Fix: a bank file name with '@' inside was shown with '@@'.
  - Minimum window size is now 880 x 640.
v1.1.0 (2026-12-21)
  GUI redesign (engine and audio output unchanged; parity 44/44).
  - Resizable layout with dark (default) and light themes, menu bar and
    keyboard shortcuts (Space, P, Ctrl+O/R/B/E, F1).
  - Readiness banner and status chips: shows what is missing (ROM, bank,
    song) and warns when only a ROM is loaded (test beeps).
  - Drag and drop of songs, ROM, banks and conf files; ROM-description
    banks are detected automatically; bank list with Remove / Up / Down
    and double-click to change the MIDI bank number.
  - Pause / Resume, elapsed / total time bar, render progress.
  - Coloured log (warnings amber, errors red), bounded size, Clear button.
  - Remembers ROM, banks, conf, driver, RAM, master, theme, window size and
    recent songs (settings.ini; size-capped and range-checked on load).
  - Helpful audio-device error, cancel reported as "Stopped.", setup guide
    and changelog windows, About box.
  - Engine: Sequence::duration_secs, Sequencer::elapsed_secs; the render
    progress callback now also reports seconds rendered.
v1.0.2 (2026-12-16)
  Audit release (robustness and input validation; audio output unchanged,
  parity with the C++ reference stays byte-identical).
  - Fix: a MIDI file with division 0 hung the renderer and filled the disk.
  - Fix: render length is capped at 6 h; a trace with a huge frame stamp
    (--replay) is refused instead of writing silence forever.
  - Fix: conf files are range-checked (cc/program 0..127, bend 0..16383);
    `cc 300 5` used to wrap to controller 44.
  - Fix: banks larger than the chip RAM are reported (and --ram hint) rather
    than silently cut off; oversize banks are rejected instead of allocating.
  - Fix: crafted SF2/SBK/MDI files can no longer cause quadratic time or
    memory (zone budget, MDI size cap, one-pass SF1 pre-emphasis).
  - Fix: the live-audio writer did not give up when the device vanished, so
    Stop and closing the window hung; it now times out after 3 s.
  - Fix: unknown options (`--wvav`) and options missing their value are
    errors instead of being taken as the song or ignored.
  - Fix: atoi read "000000000005" as 0; ROM read is bounded; trace and
    note-dump files are closed on cancel/error; a GUI cancel says "Stopped."
  - Perf: WAV writer reuses one buffer.
v1.0.1 (2026-11-29)
  - Fix: a clear warning when playback starts with no bank loaded. A wave
    ROM holds raw samples only; without SYNTHGM.SBK / 1mgm.sf2 /
    SBAWE32.MDI every note played the built-in test sine with no
    explanation. The GUI now asks before Play / Render WAV in that case.
  - New note when a ROM is loaded but no bank uses ROM samples.
  - Corrected the misleading "the C build would render substitute voices
    with its own float core" note: audio comes from the 86Box chip in both
    builds; uncovered notes play the test sine.
  - GUI: song / bank checks now run before the save-file picker.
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
