# awe32emu_rs v1.0.1 — Usage

```
awe32emu_rs <file.mid|file.xmi> [options]
awe32emu_rs [--gui]
```

## Options

| option | meaning |
|---|---|
| `--rom <file>` | Wave ROM of the card: a raw 1 MB dump. The AWE-DUMP variant with an extra leading word is detected automatically. Files smaller than 1,048,574 bytes are rejected. |
| `--sf <file>[@N]`, `--sbk` | Bank in `.sf2`, `.sbk` (SF1) or `.mdi` format (the GM presets compiled into `SBAWE32.MDI`). `@N` loads the bank's bank-0 presets as MIDI bank N, selected with CC0. Can be given several times; later banks override earlier ones. |
| `--rombank <file>[@N]` | A bank that only *describes* the ROM contents (e.g. `1mgm.sf2`). Its samples are played from the ROM. |
| `--driver dos\|win95\|sdk` | Creative driver variant: `dos` = `SBAWE32.MDI` (Miles/AIL games), `win95` = `SBAWE.VXD` (the default), `sdk` = the AWE32 DOS SDK, as DOSMid uses it. |
| `--wav <file>` | Render to a WAV file (16-bit, stereo, 44.1 kHz) instead of playing live. The chip latency of 980 frames is trimmed from the start, and 1.5 s of tail is added. |
| `--audio cpal\|null` | Live output. `null` plays in real time with no sound. |
| `--ram <KB>` | Onboard DRAM of the chip in KB. Default 8192; range 0–28672. |
| `--conf <file>` | Initial channel state, as a game sends it (see below). |
| `--master-volume N` | AIL master volume, 0–127. Overrides `master_volume` in the conf file. |
| `--tracks list` | Channel filter. `1,2,10` plays only those channels; `-10,-2` plays all except those. |
| `--trace <file>` | Record every port write as `<frame> <port> <value>`. The DRAM image is also written, to `<file>.dram.raw`. |
| `--replay <trace>` | Feed a trace straight into the chip. Needs `--wav`; no song is given. |
| `--dump-notes <csv>` | Write the intermediate register values of every note-on to a CSV file. |
| `--debug-voices <n>` | Print the first n started voices and their registers. |
| `--export-sf2 <file>` | Write all loaded banks, with the ROM samples included, as one SF2 file, then exit. |
| `--chip 86box` | Accepted for compatibility. `ours` prints a warning and uses 86box. |
| `--version`, `--changelog`, `-h` | Print the version, the embedded changelog, or the help text. |

Exit status: 0 on success, 1 on bad options or on a file that cannot be
read or written. A bank that fails to load prints a warning and is skipped,
as in the C++ program.

## Conf files

Each command is sent to **all 16 channels**, in file order. `#` starts a
comment.

```
cc 101 0          # RPN MSB  (order matters: RPN before data entry)
cc 100 0          # RPN LSB
cc 6 12           # bend range 12 semitones
cc 7 127
cc 91 40          # reverb send
program 0
bend 8192         # 0..16383, 8192 = centre
master_volume 100 # 0..127, scales every CC7
trigger_mute 1    # CC119 value 0 also sends CC11 = 0
```

## GUI

1. Choose a **Song**, the **Wave ROM** and, optionally, a **Conf** file.
2. Add banks:
   * **+** adds a RAM bank (`.sf2`, `.sbk` or `.mdi`).
   * **+R** adds a bank that describes the ROM.
   * For each bank you are asked for an optional MIDI bank number, the same as `@N` on the command line.
   * **-** removes the selected bank.
   * Load at least one bank. With only a ROM, every note plays a test sine.
     For General MIDI, add `SYNTHGM.SBK` with **+** or `1mgm.sf2` with **+R**.
     The GUI asks before Play or Render if the list is empty.
3. Pick the driver, the RAM size, the master volume and the channels.
4. Choose what to do:
   * **Play** plays live.
   * **Stop** cancels whatever is running.
   * **Render WAV…** writes a WAV file and shows progress.
   * **Export SF2…** writes the loaded banks as one SF2 file.

Each job builds a fresh synth on a worker thread, so the window stays
responsive. Log output appears in the panel at the bottom.

## Testing (developers)

```sh
python3 tools/gen_fixtures.py /tmp/fx    # synthetic ROM, banks, songs, conf
AWE_FIXTURES=/tmp/fx cargo test --release  # unit tests + parser/synth fuzzing
tools/parity.sh <C++ AWE32Emu> target/release/awe32emu_rs /tmp/fx
```

`parity.sh` runs 44 cases and compares the outputs of the two programs
byte for byte:

* the three drivers × MIDI/XMI;
* the AWE-DUMP ROM, ROM banks, SBK banks, conf files, channel filters and RAM sizes;
* the fallback sine voice;
* traces, DRAM images and note dumps, and replay;
* SF2 export.
