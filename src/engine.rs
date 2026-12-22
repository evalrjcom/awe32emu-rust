// awe32emu_rs v1.2.0 — engine.rs
// Session setup shared by the CLI and the FLTK GUI: wave ROM, chip start,
// banks, DRAM upload, power-on init, conf files, WAV rendering, trace replay.
// Follows the exact ordering of the C++ main() so output is bit-identical.
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::midi::{Sequence, Sequencer};
use crate::soundfont::Version;
use crate::synth::Synth;
use crate::tables::Driver;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};

pub const SAMPLE_RATE: u32 = 44100;
pub const FRAMES_PER_BUFFER: usize = 1024;
pub const TAIL_SECONDS: f64 = 1.5;
/// v1.0.2: hard cap on rendered length (6 h = 3.8 GB of 16-bit stereo, just
/// under the 4 GB RIFF limit). A crafted song/trace with an absurd tick or
/// frame stamp used to write silence until the disk was full.
pub const MAX_RENDER_FRAMES: u64 = 6 * 3600 * SAMPLE_RATE as u64;
/// Upper bounds for text inputs (a conf file is a few lines; traces are big).
const MAX_CONF_BYTES: u64 = 1 << 20;
const MAX_TRACE_BYTES: u64 = 512 << 20;
/// The 86Box core refuses ROMs shorter than this (a dump without the AWE-DUMP word).
pub const MIN_ROM_BYTES: u64 = 1_048_574;

// ------------------------------------------------------------------ WAV
/// 16-bit stereo PCM writer; header is rewritten with the real size on close.
pub struct WavWriter { f: BufWriter<File>, data_bytes: u64, closed: bool, scratch: Vec<u8> }

impl WavWriter {
    pub fn create(path: &str) -> std::io::Result<Self> {
        let mut w = WavWriter { f: BufWriter::new(File::create(path)?), data_bytes: 0, closed: false, scratch: Vec::new() };
        w.header(0)?;
        Ok(w)
    }
    fn header(&mut self, data: u32) -> std::io::Result<()> {
        let f = &mut self.f;
        f.write_all(b"RIFF")?; f.write_all(&36u32.wrapping_add(data).to_le_bytes())?;
        f.write_all(b"WAVEfmt ")?; f.write_all(&16u32.to_le_bytes())?;
        f.write_all(&1u16.to_le_bytes())?; f.write_all(&2u16.to_le_bytes())?;
        f.write_all(&SAMPLE_RATE.to_le_bytes())?; f.write_all(&(SAMPLE_RATE * 4).to_le_bytes())?;
        f.write_all(&4u16.to_le_bytes())?; f.write_all(&16u16.to_le_bytes())?;
        f.write_all(b"data")?; f.write_all(&data.to_le_bytes())
    }
    pub fn write(&mut self, stereo: &[i16]) -> std::io::Result<()> {
        // one bulk conversion into a reused buffer (no allocation per block)
        self.scratch.clear();
        for s in stereo { self.scratch.extend_from_slice(&s.to_le_bytes()); }
        self.f.write_all(&self.scratch)?;
        self.data_bytes += self.scratch.len() as u64;
        Ok(())
    }
    pub fn close(mut self) -> std::io::Result<()> { self.finish() }
    fn finish(&mut self) -> std::io::Result<()> {
        if self.closed { return Ok(()); }
        self.closed = true;
        // RIFF sizes are 32-bit; a >4 GB render is clamped (C wraps silently)
        let data = self.data_bytes.min(u32::MAX as u64 - 36) as u32;
        self.f.seek(SeekFrom::Start(0))?;
        self.header(data)?;
        self.f.flush()
    }
}

impl Drop for WavWriter { fn drop(&mut self) { let _ = self.finish(); } }

// ------------------------------------------------------------------ conf
#[derive(Clone, Copy, Debug)]
pub enum ConfMsg { Control(i32, i32), Program(i32), Bend(i32) }

#[derive(Clone, Debug, Default)]
pub struct Conf { pub msgs: Vec<ConfMsg>, pub master: Option<i32>, pub trigger_mute: bool }

/// Parse a channel conf file (`cc N V`, `program N`, `bend V`, `trigger_mute 0|1`, `master_volume N`).
pub fn load_conf(path: &str) -> Result<Conf, String> {
    let f = File::open(path).map_err(|_| format!("cannot open '{path}'"))?;
    // v1.0.2: bound the size (a conf is a few lines) so `.lines()` cannot buffer a huge file
    if f.metadata().map(|m| m.len() > MAX_CONF_BYTES).unwrap_or(false) { return Err(format!("'{path}' is too large for a conf file")); }
    let mut c = Conf::default();
    for (i, line) in BufReader::new(f).lines().enumerate() {
        let line = line.map_err(|e| format!("{path}: {e}"))?;
        let n = i + 1;
        let body = line.split('#').next().unwrap_or("");
        let mut it = body.split_whitespace();
        let Some(word) = it.next() else { continue };
        let mut num = || it.next().and_then(|s| s.parse::<i32>().ok());
        match word {
            // v1.0.2: values were cast with `as u8` / `as i16`, so `cc 300 5` silently
            // became controller 44 and `bend 99999999` wrapped. Reject out-of-range input.
            "cc" => match (num(), num()) {
                (Some(a), Some(b)) if (0..=127).contains(&a) && (0..=127).contains(&b) => c.msgs.push(ConfMsg::Control(a, b)),
                _ => return Err(format!("{path}:{n}: `cc` wants a controller number 0..127 and a value 0..127")),
            },
            "program" => match num() {
                Some(p) if (0..=127).contains(&p) => c.msgs.push(ConfMsg::Program(p)),
                _ => return Err(format!("{path}:{n}: `program` wants a program number 0..127")),
            },
            "bend" => match num() {
                Some(b) if (0..=16383).contains(&b) => c.msgs.push(ConfMsg::Bend(b)),
                _ => return Err(format!("{path}:{n}: `bend` wants a value 0..16383")),
            },
            "trigger_mute" => c.trigger_mute = num().ok_or(format!("{path}:{n}: `trigger_mute` wants 0 or 1"))? != 0,
            "master_volume" => match num() {
                Some(v) if (0..=127).contains(&v) => c.master = Some(v),
                _ => return Err(format!("{path}:{n}: `master_volume` wants a value 0..127")),
            },
            w => return Err(format!("{path}:{n}: unknown command '{w}'")),
        }
    }
    Ok(c)
}

/// Every conf message goes to all 16 channels (channel-major, as the C does).
pub fn apply_conf(s: &mut Synth, msgs: &[ConfMsg]) {
    for ch in 0..16u8 {
        for m in msgs {
            match *m {
                ConfMsg::Control(a, b) => s.control_change(ch, a as u8, b as u8),
                ConfMsg::Program(a) => s.program_change(ch, a as u8),
                ConfMsg::Bend(a) => s.pitch_bend(ch, (a - 8192) as i16),
            }
        }
    }
}

// ------------------------------------------------------------------ options
#[derive(Clone, Debug)]
pub struct BankArg { pub path: String, pub in_rom: bool, pub midi_bank: i32 }

/// `file@N` -> (file, N) when N is all digits, else (file, -1).
pub fn split_bank(a: &str) -> (String, i32) {
    if let Some(at) = a.rfind('@') {
        let tail = &a[at + 1..];
        if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
            return (a[..at].to_string(), tail.parse::<i64>().map(|v| v.min(i32::MAX as i64) as i32).unwrap_or(-1));
        }
    }
    (a.to_string(), -1)
}

/// `--tracks 1,2,-9` -> channel mask (whitelist, then blacklist).
pub fn parse_tracks(list: &str) -> u16 {
    let (mut allow, mut deny) = (0u16, 0u16);
    for part in list.split(',') {
        let n: i32 = atoi(part);
        if (1..=16).contains(&n) { allow |= 1 << (n - 1); }
        if (-16..=-1).contains(&n) { deny |= 1 << (-n - 1); }
    }
    (if allow != 0 { allow } else { 0xFFFF }) & !deny
}

/// C atoi: leading whitespace, optional sign, digits; garbage -> 0.
pub fn atoi(s: &str) -> i32 {
    let s = s.trim_start();
    let (neg, rest) = match s.as_bytes().first() { Some(b'-') => (true, &s[1..]), Some(b'+') => (false, &s[1..]), _ => (false, s) };
    // v1.0.2: skip leading zeros first; `take(10)` used to read "0000000000005" as 0 (C gives 5)
    let digits: String = rest.trim_start_matches('0').chars().take_while(|c| c.is_ascii_digit()).take(10).collect();
    let v = digits.parse::<i64>().unwrap_or(0);
    (if neg { -v } else { v }).clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

#[derive(Clone, Debug)]
pub struct Options {
    pub rom: Option<String>,
    pub banks: Vec<BankArg>,
    pub driver: Driver,
    pub ram_kb: i32,
    pub master_volume: i32,
    pub master_from_cmdline: bool,
    pub channel_mask: u16,
    pub conf: Option<String>,
    pub debug_voices: i32,
    pub dump_notes: Option<String>,
    pub trace: Option<String>,
    pub replay: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { rom: None, banks: Vec::new(), driver: Driver::Win95, ram_kb: 8192, master_volume: 127,
            master_from_cmdline: false, channel_mask: 0xFFFF, conf: None, debug_voices: 0, dump_notes: None,
            trace: None, replay: false }
    }
}

/// Read a raw ROM file as little-endian words (bounded by MIN/MAX checks).
pub fn read_rom_words(path: &str) -> Result<Vec<i16>, String> {
    let len = std::fs::metadata(path).map_err(|_| format!("cannot open wave ROM '{path}'"))?.len();
    if len < MIN_ROM_BYTES { return Err(format!("wave ROM '{path}' has only {len} B, the 86box chip needs 1 MB")); }
    if len > 64 << 20 { return Err(format!("wave ROM '{path}' is too large ({len} B)")); }
    // read at most the checked size (+1) so a file that grows after the check cannot exhaust memory
    let mut raw = Vec::with_capacity(len as usize);
    std::fs::File::open(path).and_then(|f| std::io::Read::read_to_end(&mut std::io::Read::take(f, (64u64 << 20) + 1), &mut raw))
        .map_err(|e| format!("cannot open wave ROM '{path}': {e}"))?;
    if raw.len() as u64 > 64 << 20 { return Err(format!("wave ROM '{path}' is too large")); }
    Ok(raw.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect())
}

pub struct Session { pub synth: Synth, pub conf: Conf }

/// Build a ready-to-play synth in the C main() order. `export` (if set) runs
/// right after the banks load and returns early with `Ok(None)`.
/// Shown (log + GUI prompt) when playback would start with zero banks.
pub const NO_BANK_WARNING: &str = "Warning: no bank loaded - every note will play a built-in test sine. \
The wave ROM holds samples only; add a bank that maps them: SYNTHGM.SBK (GUI '+', CLI --sf) \
or 1mgm.sf2 (GUI '+R', CLI --rombank); for DOS games SBAWE32.MDI with driver dos.";

pub fn build_session(o: &Options, export: Option<&str>, log: &mut dyn FnMut(&str)) -> Result<Option<Session>, String> {
    let mut conf = Conf::default();
    let mut master = o.master_volume;
    if let Some(p) = &o.conf {
        conf = load_conf(p).map_err(|e| format!("Error in the configuration: {e}"))?;
        if let Some(m) = conf.master { if !o.master_from_cmdline { master = m; } }
    }
    let mut synth = Synth::new();
    let mut chip_rom: Vec<i16> = Vec::new();
    if let Some(rom) = &o.rom {
        match synth.load_wave_rom(rom) {
            Ok(()) => log(&format!("Wave ROM '{rom}' loaded ({} samples).", synth.core_ref().rom().len())),
            Err(e) => log(&format!("Warning: {e}")),
        }
        chip_rom = read_rom_words(rom).map_err(|e| format!("Could not switch on the 86box chip: {e}"))?;
    } else {
        log("Warning: no --rom given; the chip runs with an empty (silent) wave ROM.");
    }
    synth.core().set_chip_ram_kb(o.ram_kb);
    synth.core().set_chip_rom_raw(chip_rom);
    synth.core().start_chip();
    log(&format!("Chip core: snd_emu8k.c from 86Box (latency {} frames).", synth.core_ref().chip_latency_frames()));
    synth.core().set_driver(o.driver);
    for b in &o.banks {
        if let Err(e) = synth.load_bank(&b.path, b.in_rom, b.midi_bank) {
            log(&format!("Warning: could not load bank '{}': {e}", b.path));
            continue;
        }
        let bk = synth.bank_at(synth.bank_count() - 1);
        let kind = if bk.name == "SBAWE32.MDI GM" { "GM presets from the SBAWE32.MDI driver" }
            else if bk.version == Version::Sf1 { "SoundFont 1.0" } else { "SoundFont 2.0" };
        let mut msg = format!("Bank '{}': {kind}, {} presets, {} instruments, {} samples",
            b.path, bk.presets.len(), bk.instruments.len(), bk.samples.len());
        if b.in_rom { msg += ", samples in the wave ROM"; }
        if b.midi_bank >= 0 { msg += &format!(", MIDI bank {}", b.midi_bank); }
        if !bk.rom_name.is_empty() { msg += &format!(", expects ROM '{}'", bk.rom_name); }
        msg.push('.');
        let rom_refs = bk.samples.iter().any(|s| s.in_rom);
        log(&msg);
        if (rom_refs || b.in_rom) && synth.core_ref().rom().is_empty() {
            log("Warning: the bank refers to samples in ROM, but no ROM is loaded (--rom).");
        }
    }
    if let Some(path) = export {
        let banks: Vec<&crate::soundfont::Bank> = (0..synth.bank_count()).map(|i| synth.bank_at(i)).collect();
        // export uses the raw ROM file words (no AWE-DUMP shift), like the C
        let rom: Vec<i16> = match &o.rom {
            Some(r) => std::fs::read(r).map(|raw| raw.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()).unwrap_or_default(),
            None => Vec::new(),
        };
        let st = crate::sfexport::export_sf2(&banks, &rom, path, path).map_err(|e| format!("SF2 export failed: {e}"))?;
        log(&format!("Written to '{path}' ({} presets, {} instruments, {} samples, {} ROM points).", st.presets, st.instruments, st.samples, st.points));
        return Ok(None);
    }
    let staged = synth.core_ref().dram().len();
    let n = synth.core().copy_dram_to_chip();
    log(&format!("Copied {n} DRAM samples into the 86box chip."));
    // v1.0.2: bank samples beyond the chip RAM were dropped without a word (notes played silence)
    if n < staged {
        log(&format!("Warning: the banks need {} KB of sample RAM but the chip has {} KB; the rest is cut off. Raise --ram (GUI: RAM KB, max 28672).",
            staged.div_ceil(512), n.div_ceil(512)));
    }
    if !o.replay { synth.core().power_on_init(); }
    log(&format!("Driver: {}", o.driver.name()));
    // v1.0.2: diagnose the most common setup mistake up front. A wave ROM
    // holds raw samples only; without a bank mapping presets onto them every
    // note falls back to the built-in test sine (sounds like beeps).
    let rom_loaded = !synth.core_ref().rom().is_empty();
    if synth.bank_count() == 0 {
        log(NO_BANK_WARNING);
    } else {
        let any_rom_bank = (0..synth.bank_count()).any(|i| {
            let bk = synth.bank_at(i);
            bk.samples_in_rom || bk.samples.iter().any(|s| s.in_rom)
        });
        if rom_loaded && !any_rom_bank {
            log("Note: no loaded bank uses ROM samples, so the wave ROM is unused. For General MIDI add SYNTHGM.SBK (+ / --sf) or 1mgm.sf2 (+R / --rombank).");
        }
        if synth.substitute_voice_possible() {
            // Audio always comes from the 86Box chip (same as the C build);
            // notes no bank covers play the built-in test sine.
            log("Note: no bank covers every note of bank 0 / program 0; notes it does not cover play the built-in test sine.");
        }
    }
    if o.debug_voices > 0 { synth.set_voice_debug(o.debug_voices); }
    synth.set_channel_mask(o.channel_mask);
    synth.set_master_volume(master);
    if let Some(t) = &o.trace {
        synth.core().open_trace(t).map_err(|_| format!("Could not open the trace '{t}'."))?;
        synth.core().power_on_init();
        let dram_path = format!("{t}.dram.raw");
        let bytes: Vec<u8> = synth.core_ref().dram().iter().flat_map(|s| s.to_le_bytes()).collect();
        if std::fs::write(&dram_path, bytes).is_ok() {
            log(&format!("Trace '{t}' + DRAM {} samples.", synth.core_ref().dram().len()));
        }
    }
    if let Some(p) = &o.dump_notes {
        if synth.open_note_dump(p).is_err() { log(&format!("Could not open '{p}'.")); }
    }
    if let Some(p) = &o.conf {
        apply_conf(&mut synth, &conf.msgs);
        let mut m = format!("Configuration '{p}': {} messages on each of the 16 channels", conf.msgs.len());
        if let Some(cm) = conf.master { m += &format!(", master volume {cm}"); }
        m.push('.');
        log(&m);
    }
    Ok(Some(Session { synth, conf }))
}

/// Progress callback: (events done, total events, seconds rendered). Return false to cancel.
pub type Progress<'a> = &'a mut dyn FnMut(usize, usize, f64) -> bool;

/// Render a song to WAV, dropping the chip latency from the start.
/// v1.0.2: output is capped at MAX_RENDER_FRAMES, and the trace/note-dump files
/// are closed on every exit path (they stayed open after an error or a cancel).
pub fn render_wav(sess: &mut Session, seq: Sequence, path: &str, cancel: &AtomicBool, progress: Progress) -> Result<(), String> {
    let r = render_wav_inner(sess, seq, path, cancel, progress);
    sess.synth.core().close_trace();
    sess.synth.close_note_dump();
    r
}

fn render_wav_inner(sess: &mut Session, seq: Sequence, path: &str, cancel: &AtomicBool, progress: Progress) -> Result<(), String> {
    let mut wav = WavWriter::create(path).map_err(|_| format!("Could not open the output file '{path}'."))?;
    let mut sq = Sequencer::new(seq);
    sq.set_trigger_mute(sess.conf.trigger_mute);
    let latency = sess.synth.core_ref().chip_latency_frames() as usize;
    let mut skip = latency;
    let mut block = vec![0i16; FRAMES_PER_BUFFER * 2];
    let mut emit = |b: &[i16], wav: &mut WavWriter| -> Result<(), String> {
        if skip >= FRAMES_PER_BUFFER { skip -= FRAMES_PER_BUFFER; return Ok(()); }
        wav.write(&b[skip * 2..]).map_err(|e| format!("Could not write '{path}': {e}"))?;
        skip = 0;
        Ok(())
    };
    let total = sq.event_count();
    let mut frames = 0u64;
    while sq.has_more_events() {
        if cancel.load(Ordering::Relaxed) { return Err("cancelled".into()); }
        if frames >= MAX_RENDER_FRAMES {
            return Err("the song is longer than 6 hours (corrupt tick values or tempo?); render stopped".into());
        }
        sq.render_block(&mut sess.synth, &mut block, FRAMES_PER_BUFFER, SAMPLE_RATE);
        frames += FRAMES_PER_BUFFER as u64;
        emit(&block, &mut wav)?;
        if !progress(sq.events_done(), total, sq.elapsed_secs()) { return Err("cancelled".into()); }
    }
    let tail_blocks = ((TAIL_SECONDS * SAMPLE_RATE as f64) / FRAMES_PER_BUFFER as f64) as usize + 1;
    let extra = tail_blocks + latency.div_ceil(FRAMES_PER_BUFFER);
    for _ in 0..extra {
        if cancel.load(Ordering::Relaxed) { return Err("cancelled".into()); }
        sq.render_block(&mut sess.synth, &mut block, FRAMES_PER_BUFFER, SAMPLE_RATE);
        emit(&block, &mut wav)?;
    }
    wav.close().map_err(|e| format!("Could not finish '{path}': {e}"))
}

/// Replay a port-write trace ("<frame> <port> <value> [w|b]") straight into the chip.
pub fn replay_trace(sess: &mut Session, trace: &str, wav_path: &str, log: &mut dyn FnMut(&str)) -> Result<(), String> {
    let f = File::open(trace).map_err(|_| format!("Could not open the trace '{trace}'."))?;
    if f.metadata().map(|m| m.len() > MAX_TRACE_BYTES).unwrap_or(false) { return Err(format!("the trace '{trace}' is too large")); }
    let mut evs: Vec<(u64, u16, u16)> = Vec::new();
    let mut byte_writes = 0usize;
    for line in BufReader::new(f).split(b'\n') {
        let line = line.map_err(|e| e.to_string())?;
        let s = String::from_utf8_lossy(&line);
        let q = s.trim_start_matches([' ', '\t']);
        match q.bytes().next() { None | Some(b'#') | Some(b'R') | Some(b'\r') => continue, _ => {} }
        let mut it = q.split_whitespace();
        let (Some(t), Some(p), Some(v)) = (it.next(), it.next(), it.next()) else { continue };
        let (Ok(t), Ok(p), Ok(v)) = (t.parse::<u64>(), u32::from_str_radix(p, 16), u32::from_str_radix(v, 16)) else { continue };
        if matches!(it.next().and_then(|w| w.chars().next()), Some('b') | Some('B')) { byte_writes += 1; continue; }
        // v1.0.2: a frame stamp like 99999999999 made the replay write silence until the disk filled
        if t > MAX_RENDER_FRAMES { return Err(format!("the trace '{trace}' has a frame stamp beyond 6 hours ({t}); refusing to render it")); }
        // ports/values are 16-bit on the chip; larger numbers were silently truncated
        if p > 0xFFFF || v > 0xFFFF { continue; }
        evs.push((t, p as u16, v as u16));
    }
    let mut wav = WavWriter::create(wav_path).map_err(|_| format!("Could not open the output file '{wav_path}'."))?;
    let mut buf = vec![0i16; FRAMES_PER_BUFFER * 2];
    let latency = sess.synth.core_ref().chip_latency_frames() as u64;
    let mut skip = latency as usize;
    let mut emit = |sess: &mut Session, frames: usize, wav: &mut WavWriter| -> Result<(), String> {
        sess.synth.core().render_block(&mut buf, frames);
        if skip >= frames { skip -= frames; return Ok(()); }
        wav.write(&buf[skip * 2..frames * 2]).map_err(|e| e.to_string())?;
        skip = 0;
        Ok(())
    };
    let mut cur = 0u64;
    for &(t, p, v) in &evs {
        while cur < t {
            let n = (FRAMES_PER_BUFFER as u64).min(t - cur) as usize;
            emit(sess, n, &mut wav)?;
            cur += n as u64;
        }
        sess.synth.core().port_out16(p, v);
    }
    let tail = 2 * SAMPLE_RATE as u64 + latency;
    let mut done = 0u64;
    while done < tail { emit(sess, FRAMES_PER_BUFFER, &mut wav)?; done += FRAMES_PER_BUFFER as u64; }
    wav.close().map_err(|e| e.to_string())?;
    let mut m = format!("Trace '{trace}': {} writes", evs.len());
    if byte_writes > 0 { m += &format!(", byte writes skipped: {byte_writes}"); }
    m += &format!(", {cur} frames -> '{wav_path}'.");
    log(&m);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tracks_mask() {
        assert_eq!(parse_tracks("1,2"), 0b11);
        assert_eq!(parse_tracks("-10"), 0xFFFF & !(1 << 9));
        assert_eq!(parse_tracks("x"), 0xFFFF);
    }
    #[test]
    fn bank_split() {
        assert_eq!(split_bank("a.sf2@3"), ("a.sf2".into(), 3));
        assert_eq!(split_bank("a@b.sf2"), ("a@b.sf2".into(), -1));
        assert_eq!(split_bank("a.sf2@"), ("a.sf2@".into(), -1));
    }
    #[test]
    fn atoi_c() {
        assert_eq!(atoi(" -12x"), -12); assert_eq!(atoi("q"), 0);
        assert_eq!(atoi("0000000000005"), 5); assert_eq!(atoi("99999999999"), i32::MAX);
    }
    #[test]
    fn conf_ranges_rejected() {
        let p = std::env::temp_dir().join(format!("awe_conf_{}.conf", std::process::id()));
        for bad in ["cc 300 5", "cc 7 128", "program 999", "bend 16384", "bend -1"] {
            std::fs::write(&p, bad).unwrap();
            assert!(load_conf(p.to_str().unwrap()).is_err(), "{bad}");
        }
        std::fs::write(&p, "cc 7 127\nprogram 127\nbend 16383\n").unwrap();
        assert_eq!(load_conf(p.to_str().unwrap()).unwrap().msgs.len(), 3);
        let _ = std::fs::remove_file(p);
    }
}
