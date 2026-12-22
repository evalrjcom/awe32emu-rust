// awe32emu_rs v1.2.0 — midi.rs
// Standard MIDI File and XMI (Miles AIL) loaders plus the frame-accurate
// sequencer (port of MidiFile.cpp, XmiFile.cpp and Sequencer.cpp).
// All parsing is bounds-checked; damaged tracks stop parsing instead of
// reading past the buffer. Files are capped to avoid memory exhaustion.
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::synth::Synth;

/// Largest song file accepted (real MIDI/XMI files are well under 1 MB).
const MAX_SONG_BYTES: u64 = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvType { NoteOff, NoteOn, PolyPressure, ControlChange, ProgramChange, ChannelPressure, PitchBend, TempoChange, EndOfTrack }

#[derive(Clone, Copy, Debug)]
pub struct MidiEvent {
    pub tick: u32,
    pub ty: EvType,
    pub channel: u8,
    pub data1: u8,
    pub data2: u8,
    pub tempo_us: u32,
}

impl MidiEvent {
    fn new(tick: u32, ty: EvType) -> Self { MidiEvent { tick, ty, channel: 0, data1: 0, data2: 0, tempo_us: 500_000 } }
}

#[derive(Clone, Debug, Default)]
pub struct Sequence {
    pub events: Vec<MidiEvent>, // sorted by tick (stable)
    pub tpq: u16,
}

impl Sequence {
    /// Length of the song in seconds, following the tempo map (used by the GUI
    /// for the time display). Excludes the reverb tail and chip latency.
    pub fn duration_secs(&self) -> f64 {
        if self.tpq == 0 { return 0.0; }
        let (mut secs, mut last, mut tempo) = (0.0f64, 0u32, 500_000u32);
        for e in &self.events {
            secs += (e.tick - last) as f64 * tempo.max(1) as f64 / 1e6 / self.tpq as f64;
            last = e.tick;
            if e.ty == EvType::TempoChange { tempo = e.tempo_us; }
        }
        secs
    }
}

fn read_file(path: &str) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Cannot open file: {path}: {e}"))?;
    if meta.len() > MAX_SONG_BYTES { return Err(format!("File too large: {path}")); }
    std::fs::read(path).map_err(|e| format!("Cannot open file: {path}: {e}"))
}

fn be32(p: &[u8]) -> u32 { u32::from_be_bytes([p[0], p[1], p[2], p[3]]) }

fn read_vlq(d: &[u8], pos: &mut usize) -> u32 {
    let mut v = 0u32;
    for _ in 0..4 {
        if *pos >= d.len() { break; }
        let b = d[*pos];
        *pos += 1;
        v = (v << 7) | (b & 0x7F) as u32;
        if b & 0x80 == 0 { break; }
    }
    v
}

/// Channel-voice message with two data bytes (shared by SMF and XMI).
fn two_byte(tick: u32, hi: u8, ch: u8, d1: u8, d2: u8) -> MidiEvent {
    let ty = match hi {
        0x80 => EvType::NoteOff,
        0x90 => if d2 == 0 { EvType::NoteOff } else { EvType::NoteOn },
        0xA0 => EvType::PolyPressure,
        0xB0 => EvType::ControlChange,
        _ => EvType::PitchBend,
    };
    MidiEvent { tick, ty, channel: ch, data1: d1, data2: d2, tempo_us: 500_000 }
}

fn parse_track(d: &[u8], out: &mut Vec<MidiEvent>) {
    let mut pos = 0usize;
    let mut tick = 0u32;
    let mut running = 0u8;
    while pos < d.len() {
        tick = tick.wrapping_add(read_vlq(d, &mut pos));
        if pos >= d.len() { break; }
        let mut status = d[pos];
        if status < 0x80 {
            if running == 0 { break; } // data without status: damaged track
            status = running;
        } else {
            pos += 1;
            if status < 0xF0 { running = status; }
        }
        let (hi, ch) = (status & 0xF0, status & 0x0F);
        if status == 0xFF {
            if pos >= d.len() { break; }
            let meta = d[pos];
            pos += 1;
            let len = read_vlq(d, &mut pos) as usize;
            if meta == 0x51 && len == 3 && pos + 3 <= d.len() {
                let mut e = MidiEvent::new(tick, EvType::TempoChange);
                e.tempo_us = ((d[pos] as u32) << 16) | ((d[pos + 1] as u32) << 8) | d[pos + 2] as u32;
                out.push(e);
            } else if meta == 0x2F {
                out.push(MidiEvent::new(tick, EvType::EndOfTrack));
            }
            pos = pos.saturating_add(len);
        } else if status == 0xF0 || status == 0xF7 {
            let len = read_vlq(d, &mut pos) as usize;
            pos = pos.saturating_add(len);
        } else if matches!(hi, 0x80 | 0x90 | 0xA0 | 0xB0 | 0xE0) {
            if pos + 2 > d.len() { break; }
            out.push(two_byte(tick, hi, ch, d[pos], d[pos + 1]));
            pos += 2;
        } else if hi == 0xC0 || hi == 0xD0 {
            if pos + 1 > d.len() { break; }
            let ty = if hi == 0xC0 { EvType::ProgramChange } else { EvType::ChannelPressure };
            out.push(MidiEvent { tick, ty, channel: ch, data1: d[pos], data2: 0, tempo_us: 500_000 });
            pos += 1;
        } else {
            break;
        }
    }
}

pub fn load_smf_bytes(buf: &[u8]) -> Result<Sequence, String> {
    if buf.len() < 14 || &buf[0..4] != b"MThd" { return Err("Missing MThd header - not a valid SMF file".into()); }
    let header_len = be32(&buf[4..]) as usize;
    let ntracks = u16::from_be_bytes([buf[10], buf[11]]);
    let division = u16::from_be_bytes([buf[12], buf[13]]);
    if division & 0x8000 != 0 { return Err("SMPTE division is not supported yet".into()); }
    // v1.0.2: division 0 freezes the sequencer clock (ticks never advance), so
    // rendering never terminated and the WAV grew until the disk was full.
    if division == 0 { return Err("Invalid division 0 (ticks per quarter note) in the MThd header".into()); }
    let mut pos = 8usize.saturating_add(header_len);
    let mut merged = Vec::new();
    for t in 0..ntracks {
        if pos.saturating_add(8) > buf.len() { break; }
        if &buf[pos..pos + 4] != b"MTrk" { return Err(format!("Expected MTrk chunk not found (track {t})")); }
        let len = be32(&buf[pos + 4..]) as usize;
        let start = pos + 8;
        let end = start.checked_add(len).filter(|&e| e <= buf.len())
            .ok_or_else(|| format!("Damaged track length {t}"))?;
        parse_track(&buf[start..end], &mut merged);
        pos = end;
    }
    merged.sort_by_key(|e| e.tick); // Vec::sort_by_key is stable, like std::stable_sort
    Ok(Sequence { events: merged, tpq: division })
}

fn read_xmi_interval(d: &[u8], pos: &mut usize) -> u32 {
    let mut v = 0u32;
    while *pos < d.len() && d[*pos] < 0x80 {
        let b = d[*pos];
        v = v.wrapping_add(b as u32);
        *pos += 1;
        if b != 0x7F { break; }
    }
    v
}

pub fn load_xmi_bytes(buf: &[u8]) -> Result<Sequence, String> {
    if buf.len() < 12 || &buf[0..4] != b"FORM" { return Err("Missing FORM header - not a valid XMI/IFF file".into()); }
    let Some(idx) = buf.windows(4).position(|w| w == b"EVNT") else {
        return Err("No EVNT chunk - not a valid XMI file (or an unsupported variant)".into());
    };
    let mut pos = idx + 4;
    if pos + 4 > buf.len() { return Err("Damaged EVNT chunk (length missing)".into()); }
    let len = be32(&buf[pos..]) as usize;
    pos += 4;
    let end = pos.saturating_add(len).min(buf.len()); // tolerate truncated files
    let d = &buf[pos..end];
    let mut events = vec![MidiEvent::new(0, EvType::TempoChange)]; // fixed 120 BPM / 60 tpq = 120 Hz
    let mut p = 0usize;
    let mut tick = 0u32;
    while p < d.len() {
        tick = tick.wrapping_add(read_xmi_interval(d, &mut p));
        if p >= d.len() { break; }
        let status = d[p];
        if status < 0x80 { break; }
        p += 1;
        let (hi, ch) = (status & 0xF0, status & 0x0F);
        if status == 0xFF {
            if p >= d.len() { break; }
            let meta = d[p];
            p += 1;
            let l = read_vlq(d, &mut p) as usize;
            if meta == 0x2F { events.push(MidiEvent::new(tick, EvType::EndOfTrack)); }
            p = p.saturating_add(l);
        } else if status == 0xF0 || status == 0xF7 {
            let l = read_vlq(d, &mut p) as usize;
            p = p.saturating_add(l);
        } else if hi == 0x90 {
            if p + 2 > d.len() { break; }
            let (note, vel) = (d[p], d[p + 1]);
            p += 2;
            let dur = read_vlq(d, &mut p);
            events.push(MidiEvent { tick, ty: EvType::NoteOn, channel: ch, data1: note, data2: vel, tempo_us: 500_000 });
            events.push(MidiEvent { tick: tick.wrapping_add(dur), ty: EvType::NoteOff, channel: ch, data1: note, data2: 0, tempo_us: 500_000 });
        } else if matches!(hi, 0x80 | 0xA0 | 0xB0 | 0xE0) {
            if p + 2 > d.len() { break; }
            let mut e = two_byte(tick, hi, ch, d[p], d[p + 1]);
            if hi == 0x80 { e.ty = EvType::NoteOff; }
            events.push(e);
            p += 2;
        } else if hi == 0xC0 || hi == 0xD0 {
            if p + 1 > d.len() { break; }
            let ty = if hi == 0xC0 { EvType::ProgramChange } else { EvType::ChannelPressure };
            events.push(MidiEvent { tick, ty, channel: ch, data1: d[p], data2: 0, tempo_us: 500_000 });
            p += 1;
        } else {
            break;
        }
    }
    events.sort_by_key(|e| e.tick);
    Ok(Sequence { events, tpq: 60 })
}

/// Load a .mid/.midi or .xmi song chosen by extension.
pub fn load_song(path: &str) -> Result<Sequence, String> {
    let ext = std::path::Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "mid" | "midi" => load_smf_bytes(&read_file(path)?),
        "xmi" => load_xmi_bytes(&read_file(path)?),
        _ => Err(format!("Unrecognised extension '{ext}' - expected .mid or .xmi")),
    }
}

/// Plays a Sequence through the Synth, dispatching events per output frame.
pub struct Sequencer {
    seq: Sequence,
    next: usize,
    cur_tick: f64,
    tempo_us: u32,
    trigger_mute: bool,
    elapsed: f64, // seconds rendered so far
}

impl Sequencer {
    pub fn new(seq: Sequence) -> Self { Sequencer { seq, next: 0, cur_tick: 0.0, tempo_us: 500_000, trigger_mute: false, elapsed: 0.0 } }
    pub fn elapsed_secs(&self) -> f64 { self.elapsed }
    pub fn set_trigger_mute(&mut self, on: bool) { self.trigger_mute = on; }
    pub fn has_more_events(&self) -> bool { self.next < self.seq.events.len() }
    pub fn event_count(&self) -> usize { self.seq.events.len() }
    pub fn events_done(&self) -> usize { self.next }

    fn ticks_per_second(&self) -> f64 {
        // tempo 0 from a damaged file would give inf; C has the same division,
        // so keep it but guard against the pathological case.
        let t = if self.tempo_us == 0 { 1 } else { self.tempo_us };
        (1_000_000.0 / t as f64) * self.seq.tpq as f64
    }

    fn dispatch(&mut self, synth: &mut Synth, e: MidiEvent) {
        match e.ty {
            EvType::NoteOn => synth.note_on(e.channel, e.data1, e.data2),
            EvType::NoteOff => synth.note_off(e.channel, e.data1),
            EvType::ProgramChange => synth.program_change(e.channel, e.data1),
            EvType::ControlChange => {
                synth.control_change(e.channel, e.data1, e.data2);
                if self.trigger_mute && e.data1 == 119 && e.data2 == 0 { synth.control_change(e.channel, 11, 0); }
            }
            EvType::PitchBend => {
                let bend = ((((e.data2 as i32) << 7) | e.data1 as i32) - 8192) as i16;
                synth.pitch_bend(e.channel, bend);
            }
            EvType::TempoChange => self.tempo_us = e.tempo_us,
            EvType::ChannelPressure => synth.channel_pressure(e.channel, e.data1),
            EvType::PolyPressure | EvType::EndOfTrack => {}
        }
    }

    /// Render `frames` stereo frames (events are dispatched frame-accurately).
    pub fn render_block(&mut self, synth: &mut Synth, out: &mut [i16], frames: usize, rate: u32) {
        for f in 0..frames {
            while self.next < self.seq.events.len() && self.seq.events[self.next].tick as f64 <= self.cur_tick {
                let e = self.seq.events[self.next];
                self.dispatch(synth, e);
                self.next += 1;
            }
            synth.render_block(&mut out[f * 2..f * 2 + 2], 1);
            self.cur_tick += self.ticks_per_second() / rate as f64;
        }
        self.elapsed += frames as f64 / rate as f64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn smf_running_status_and_zero_velocity() {
        let trk: Vec<u8> = vec![0x00, 0x90, 60, 100, 0x10, 60, 0, 0x00, 0xFF, 0x2F, 0x00];
        let mut f = b"MThd".to_vec();
        f.extend_from_slice(&[0, 0, 0, 6, 0, 0, 0, 1, 0, 96]);
        f.extend_from_slice(b"MTrk");
        f.extend_from_slice(&(trk.len() as u32).to_be_bytes());
        f.extend_from_slice(&trk);
        let s = load_smf_bytes(&f).unwrap();
        assert_eq!(s.tpq, 96);
        assert_eq!(s.events[0].ty, EvType::NoteOn);
        assert_eq!(s.events[1].ty, EvType::NoteOff);
        assert_eq!(s.events[1].tick, 0x10);
    }
    #[test]
    fn smf_bad_track_length_rejected() {
        let mut f = b"MThd".to_vec();
        f.extend_from_slice(&[0, 0, 0, 6, 0, 0, 0, 1, 0, 96]);
        f.extend_from_slice(b"MTrk");
        f.extend_from_slice(&0xFFFF_FFF0u32.to_be_bytes());
        assert!(load_smf_bytes(&f).is_err());
    }
    #[test]
    fn duration_follows_tempo_map() {
        let mk = |tick, ty| { let mut e = MidiEvent::new(tick, ty); if ty == EvType::TempoChange { e.tempo_us = 250_000; } e };
        // 96 tpq: 96 ticks at 500000 us = 0.5 s, then tempo 250000: 96 ticks = 0.25 s
        let s = Sequence { tpq: 96, events: vec![mk(96, EvType::NoteOn), mk(96, EvType::TempoChange), mk(192, EvType::NoteOff)] };
        assert!((s.duration_secs() - 0.75).abs() < 1e-9);
        assert_eq!(Sequence::default().duration_secs(), 0.0);
    }
    #[test]
    fn smf_division_zero_rejected() { // v1.0.2: used to hang the renderer
        let mut f = b"MThd".to_vec();
        f.extend_from_slice(&[0, 0, 0, 6, 0, 0, 0, 1, 0, 0]);
        f.extend_from_slice(b"MTrk\0\0\0\0");
        assert!(load_smf_bytes(&f).is_err());
    }
    #[test]
    fn xmi_truncated_does_not_panic() {
        let mut f = b"FORM\0\0\0\x10XDIRINFO".to_vec();
        f.extend_from_slice(b"EVNT\xFF\xFF\xFF\xFF\x90\x3C");
        let s = load_xmi_bytes(&f).unwrap();
        assert_eq!(s.tpq, 60);
    }
}
