// awe32emu_rs v1.2.0 — main.rs
// Rust + FLTK port of AWE32Emu (Sound Blaster AWE32 / EMU8000 MIDI & XMI player).
// CLI compatible with the C++ AWE32Emu; without arguments (or with --gui)
// the FLTK front end starts.
// SPDX-License-Identifier: GPL-2.0-or-later

#![forbid(unsafe_code)]

mod chip;
mod core;
mod engine;
mod midi;
mod sfexport;
mod soundfont;
mod synth;
mod tables;
#[cfg(feature = "audio")]
mod audio;
#[cfg(feature = "fltk-gui")]
mod gui;
#[cfg(feature = "fltk-gui")]
mod widgets;
#[cfg(any(feature = "fltk-gui", test))]
mod settings;

use engine::{BankArg, Options};
use std::process::ExitCode;

/// Single source of truth: Cargo.toml `version` (1.2.0).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// println! that ignores EPIPE instead of panicking (CLI output piped to `head`).
#[macro_export]
macro_rules! say {
    ($($t:tt)*) => {{ use std::io::Write; let _ = writeln!(std::io::stdout(), $($t)*); }};
}
pub const APP_NAME: &str = concat!("awe32emu_rs v", env!("CARGO_PKG_VERSION"));

/// Embedded changelog (SemVer); single source is CHANGELOG.md.
pub const CHANGELOG: &str = include_str!("../CHANGELOG.md");

fn usage() {
    say!("{APP_NAME} - .mid/.xmi player through an EMU8000 emulation (Sound Blaster AWE32)

Usage:
  awe32emu_rs <file.mid|file.xmi> [options]
  awe32emu_rs [--gui]                start the FLTK front end

Options:
  --rom <file>        Wave ROM of the card (raw 1 MB dump, e.g. awe32.raw)
  --rombank <file>    A bank that only DESCRIBES the ROM contents (e.g. 1mgm.sf2)
  --sf <file>[@N]     Bank - .sbk, .sf2 or .mdi; @N loads it as MIDI bank N
  --wav <file>        Write the output to a .wav instead of playing it live
  --audio cpal|null   Output for live playback (default cpal)
  --driver dos|win95|sdk  Creative driver variant; default win95
  --chip 86box        Chip core (the only one in this port)
  --ram <KB>          DRAM of the chip in KB, default 8192
  --conf <file>       Initial state of the MIDI channels, as a game sends it
  --master-volume N   Master volume 0..127 (default 127)
  --tracks 1,2,3      Only these MIDI channels (1..16); -8,-9 = all but these
  --trace <file>      Record the port writes
  --replay <trace>    Play a port-write trace through the chip (needs --wav)
  --dump-notes <csv>  Intermediate values at note-on
  --debug-voices <n>  Print the first n started voices with their registers
  --export-sf2 <file> Write the loaded banks (ROM included) as one .sf2
  --version, --changelog, -h/--help

Typical use:
  awe32emu_rs song.mid --rom awe32.raw --sf SBAWE32.MDI --driver dos --wav out.wav");
}

/// Options of the C++ 'ours' core: accepted (with their argument) and ignored.
const IGNORED_WITH_ARG: &[&str] = &["--interp", "--reverb", "--chorus", "--rev-room", "--rev-damp", "--rev-return",
    "--cho-return", "--filter-top", "--cutoff-base", "--q-cutoff-shift", "--q-base", "--filter-atten",
    "--resonance-db", "--resonance-curve", "--sinc-taps", "--hold-scale", "--decay-scale", "--attack-scale",
    "--cutoff-map", "--filter-mode", "--pan", "--loop-wrap", "--eq", "--filter-poles"];

const KNOWN_WITH_ARG: &[&str] = &["--sf", "--sbk", "--rombank", "--tracks", "--debug-voices", "--rom", "--wav", "--audio",
    "--trace", "--replay", "--export-sf2", "--master-volume", "--dump-notes", "--conf", "--ram", "--chip", "--driver"];

fn run_cli(args: Vec<String>) -> ExitCode {
    let mut o = Options::default();
    let (mut input, mut wav, mut audio, mut replay, mut export) = (None::<String>, None::<String>, None::<String>, None::<String>, None::<String>);
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        let has = i + 1 < args.len();
        macro_rules! next { () => {{ i += 1; args[i].clone() }}; }
        match a {
            "--sf" | "--sbk" if has => { let (p, b) = engine::split_bank(&next!()); o.banks.push(BankArg { path: p, in_rom: false, midi_bank: b }); }
            "--rombank" if has => { let (p, b) = engine::split_bank(&next!()); o.banks.push(BankArg { path: p, in_rom: true, midi_bank: b }); }
            "--tracks" if has => o.channel_mask = engine::parse_tracks(&next!()),
            "--debug-voices" if has => o.debug_voices = engine::atoi(&next!()),
            "--rom" if has => o.rom = Some(next!()),
            "--wav" if has => wav = Some(next!()),
            "--audio" if has => audio = Some(next!()),
            "--trace" if has => o.trace = Some(next!()),
            "--replay" if has => replay = Some(next!()),
            "--export-sf2" if has => export = Some(next!()),
            "--master-volume" if has => { o.master_volume = engine::atoi(&next!()).clamp(0, 127); o.master_from_cmdline = true; }
            "--dump-notes" if has => o.dump_notes = Some(next!()),
            "--conf" if has => o.conf = Some(next!()),
            "--ram" if has => o.ram_kb = engine::atoi(&next!()),
            "--chip" if has => match next!().as_str() {
                "86box" => {}
                "ours" | "nas" => eprintln!("Warning: the 'ours' chip core is not part of this port; using 86box."),
                c => { eprintln!("Unknown --chip '{c}'; known are ours and 86box."); return ExitCode::from(1); }
            },
            "--driver" if has => {
                let n = next!();
                match tables::Driver::from_name(&n) {
                    Some(d) => o.driver = d,
                    None => { eprintln!("Unknown driver variant '{n}'. Use 'dos', 'win95' or 'sdk'."); return ExitCode::from(1); }
                }
            }
            "-h" | "--help" => { usage(); return ExitCode::SUCCESS; }
            "--version" => { say!("{APP_NAME} (version {VERSION})"); return ExitCode::SUCCESS; }
            "--changelog" => { { use std::io::Write; let _ = std::io::stdout().write_all(CHANGELOG.as_bytes()); }; return ExitCode::SUCCESS; }
            x if IGNORED_WITH_ARG.contains(&x) && has => { i += 1; eprintln!("Warning: {x} applies to the 'ours' core only; ignored."); }
            // v1.0.2: a known option without its value (`--wav` last) or a typo such as `--wvav`
            // used to be taken as the song / ignored, ending in live playback or a confusing error.
            x if x.starts_with("--") => {
                if KNOWN_WITH_ARG.contains(&x) || IGNORED_WITH_ARG.contains(&x) { eprintln!("Option {x} needs a value."); }
                else { eprintln!("Unknown option '{x}'. Try --help."); }
                return ExitCode::from(1);
            }
            x => if input.is_none() { input = Some(x.to_string()) },
        }
        i += 1;
    }
    if let Some(a) = &audio {
        if wav.is_none() && a != "cpal" && a != "null" {
            eprintln!("Could not open the audio output '{a}': unknown output (available: cpal, null)");
            return ExitCode::from(1);
        }
    }
    if input.is_none() && export.is_none() && replay.is_none() {
        eprintln!("No input file.\n");
        usage();
        return ExitCode::from(1);
    }
    let seq = match &input {
        Some(p) => match midi::load_song(p) {
            Ok(s) => { say!("Loaded: {p} ({} events, {} ticks per quarter note)", s.events.len(), s.tpq); Some(s) }
            Err(e) => { eprintln!("Error loading '{p}': {e}"); return ExitCode::from(1); }
        },
        None => None,
    };
    o.replay = replay.is_some();
    let mut log = |m: &str| { if m.starts_with("Warning") || m.starts_with("Could") { eprintln!("{m}") } else { say!("{m}") } };
    let mut sess = match engine::build_session(&o, export.as_deref(), &mut log) {
        Ok(Some(s)) => s,
        Ok(None) => return ExitCode::SUCCESS, // export done
        Err(e) => { eprintln!("{e}"); return ExitCode::from(1); }
    };
    if let Some(r) = &replay {
        let Some(w) = &wav else { eprintln!("--replay needs --wav <file>."); return ExitCode::from(1); };
        return match engine::replay_trace(&mut sess, r, w, &mut log) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => { eprintln!("{e}"); ExitCode::from(1) }
        };
    }
    let seq = seq.unwrap_or_default();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    if let Some(w) = &wav {
        say!("Rendering to '{w}'...");
        if let Err(e) = engine::render_wav(&mut sess, seq, w, &cancel, &mut |_, _, _| true) {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
        say!("Done.");
        return ExitCode::SUCCESS;
    }
    play_live(&mut sess, seq, audio.as_deref().unwrap_or("cpal"))
}

/// Real-time playback of a song (CLI). `null` paces in real time without sound.
fn play_live(sess: &mut engine::Session, seq: midi::Sequence, out: &str) -> ExitCode {
    use engine::{FRAMES_PER_BUFFER, SAMPLE_RATE, TAIL_SECONDS};
    let mut sq = midi::Sequencer::new(seq);
    sq.set_trigger_mute(sess.conf.trigger_mute);
    let mut block = vec![0i16; FRAMES_PER_BUFFER * 2];
    let tail_blocks = ((TAIL_SECONDS * SAMPLE_RATE as f64) / FRAMES_PER_BUFFER as f64) as usize + 1;
    let block_time = std::time::Duration::from_secs_f64(FRAMES_PER_BUFFER as f64 / SAMPLE_RATE as f64);
    #[cfg(feature = "audio")]
    let dev = if out == "cpal" {
        match audio::AudioOut::open(SAMPLE_RATE) {
            Ok(d) => Some(d),
            Err(e) => { eprintln!("Could not open the audio output 'cpal': {e}"); return ExitCode::from(1); }
        }
    } else { None };
    #[cfg(not(feature = "audio"))]
    if out != "null" {
        eprintln!("This build has no audio output for live playback; use --wav <file> or --audio null.");
        return ExitCode::from(1);
    }
    say!("Playing through {out}... (Ctrl+C to stop)");
    let mut blocks = 0usize;
    let mut rendered = 0u32;
    let start = std::time::Instant::now();
    while sq.has_more_events() || blocks < tail_blocks {
        if !sq.has_more_events() { blocks += 1; }
        sq.render_block(&mut sess.synth, &mut block, FRAMES_PER_BUFFER, SAMPLE_RATE);
        #[cfg(feature = "audio")]
        if let Some(d) = &dev { if !d.write(&block) { break; } continue; }
        // null output: pace against the wall clock (no drift accumulation)
        rendered += 1;
        let due = start + block_time * rendered;
        if let Some(wait) = due.checked_duration_since(std::time::Instant::now()) { std::thread::sleep(wait); }
    }
    #[cfg(feature = "audio")]
    if let Some(d) = dev { d.close(); }
    say!("Done.");
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let want_gui = args.len() < 2 || args.iter().any(|a| a == "--gui");
    if want_gui {
        #[cfg(feature = "fltk-gui")]
        { gui::run(); return ExitCode::SUCCESS; }
        #[cfg(not(feature = "fltk-gui"))]
        { usage(); return ExitCode::from(1); }
    }
    run_cli(args)
}

#[cfg(test)]
mod fuzz {
    //! Mutation fuzzing of every file parser (no external crates): random
    //! byte flips / truncations / length-field corruption must never panic.
    use super::*;
    struct Rng(u64);
    impl Rng { fn next(&mut self) -> u64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; self.0 } }

    fn mutate(r: &mut Rng, base: &[u8]) -> Vec<u8> {
        let mut v = base.to_vec();
        match r.next() % 4 {
            0 => v.truncate((r.next() as usize) % (v.len() + 1)),
            1 => for _ in 0..1 + r.next() % 16 { let i = (r.next() as usize) % v.len().max(1); if !v.is_empty() { v[i] = r.next() as u8; } },
            2 => for _ in 0..1 + r.next() % 4 { // smash a 32-bit field
                if v.len() >= 4 { let i = (r.next() as usize) % (v.len() - 3); v[i..i + 4].copy_from_slice(&(r.next() as u32).to_le_bytes()); } },
            _ => { let i = (r.next() as usize) % (v.len() + 1); let n = (r.next() % 64) as usize; v.splice(i..i, (0..n).map(|_| r.next() as u8)); }
        }
        v
    }

    fn fixture(name: &str) -> Option<Vec<u8>> {
        let dir = std::env::var("AWE_FIXTURES").unwrap_or_else(|_| "/tmp/fx".into());
        std::fs::read(format!("{dir}/{name}")).ok()
    }

    #[test]
    fn fuzz_song_parsers() {
        let mut r = Rng(0x9E3779B97F4A7C15);
        for (name, xmi) in [("song.mid", false), ("song.xmi", true)] {
            let Some(base) = fixture(name) else { eprintln!("skip: no fixture {name}"); return };
            for _ in 0..20000 {
                let m = mutate(&mut r, &base);
                let _ = if xmi { midi::load_xmi_bytes(&m) } else { midi::load_smf_bytes(&m) };
            }
        }
    }

    #[test]
    fn fuzz_bank_parser_and_voice_setup() {
        let mut r = Rng(0xD1B54A32D192ED03);
        for name in ["bank.sf2", "bank.sbk", "romdesc.sf2"] {
            let Some(base) = fixture(name) else { eprintln!("skip: no fixture {name}"); return };
            for _ in 0..4000 {
                let m = mutate(&mut r, &base);
                if let Ok(b) = soundfont::load_bytes(m, "fuzz") {
                    // every region of every preset must convert without panicking
                    for p in &b.presets {
                        for key in [0, 60, 127] {
                            for reg in b.select(p.bank, p.program, key, 100) {
                                for d in [tables::Driver::Dos, tables::Driver::Win95, tables::Driver::Sdk] {
                                    let _ = soundfont::make_voice_params(&b, &reg, key, 100, 0x200032, 495, d);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn fuzz_synth_end_to_end() {
        // mutated banks through the full synth (allocation, register writes, render)
        let mut r = Rng(0x2545F4914F6CDD1D);
        let Some(base) = fixture("bank.sf2") else { return };
        let tmp = std::env::temp_dir().join(format!("awe_fuzz_{}.sf2", std::process::id()));
        for i in 0..150 {
            std::fs::write(&tmp, mutate(&mut r, &base)).unwrap();
            let mut s = synth::Synth::new();
            s.core().set_driver([tables::Driver::Dos, tables::Driver::Win95, tables::Driver::Sdk][i % 3]);
            s.core().set_chip_ram_kb([0, 512, 8192][i % 3]);
            s.core().start_chip();
            let _ = s.load_bank(tmp.to_str().unwrap(), i % 5 == 0, -1);
            s.core().copy_dram_to_chip();
            s.core().power_on_init();
            let mut buf = vec![0i16; 64 * 2];
            for n in 0..40u8 {
                s.program_change(n % 16, n % 4);
                s.note_on(n % 16, 20 + n * 2, 1 + n * 3);
                s.pitch_bend(n % 16, (n as i16 - 20) * 400);
                s.render_block(&mut buf, 64);
                if n % 3 == 0 { s.note_off(n % 16, 20 + n * 2); }
            }
        }
        let _ = std::fs::remove_file(tmp);
    }
}
