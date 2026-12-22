//! awe32emu_rs v1.2.0 — soundfont.rs
//! SoundFont 1 (.SBK), SoundFont 2 (.SF2) and SBAWE32.MDI loader, preset
//! selection and conversion of generators to EMU8000 register values.
//! Port of AWE32Emu `SoundFont.cpp`. All chunk/table reads are bounds-checked
//! (the original trusted chunk sizes and MDI table offsets).

use crate::tables::Driver;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

#[allow(dead_code)]
pub mod gen {
    pub const START_ADDRS_OFFSET: usize = 0;
    pub const END_ADDRS_OFFSET: usize = 1;
    pub const STARTLOOP_ADDRS_OFFSET: usize = 2;
    pub const ENDLOOP_ADDRS_OFFSET: usize = 3;
    pub const START_ADDRS_COARSE_OFFSET: usize = 4;
    pub const MOD_LFO_TO_PITCH: usize = 5;
    pub const VIB_LFO_TO_PITCH: usize = 6;
    pub const MOD_ENV_TO_PITCH: usize = 7;
    pub const INITIAL_FILTER_FC: usize = 8;
    pub const INITIAL_FILTER_Q: usize = 9;
    pub const MOD_LFO_TO_FILTER_FC: usize = 10;
    pub const MOD_ENV_TO_FILTER_FC: usize = 11;
    pub const END_ADDRS_COARSE_OFFSET: usize = 12;
    pub const MOD_LFO_TO_VOLUME: usize = 13;
    pub const CHORUS_EFFECTS_SEND: usize = 15;
    pub const REVERB_EFFECTS_SEND: usize = 16;
    pub const PAN: usize = 17;
    pub const DELAY_MOD_LFO: usize = 21;
    pub const FREQ_MOD_LFO: usize = 22;
    pub const DELAY_VIB_LFO: usize = 23;
    pub const FREQ_VIB_LFO: usize = 24;
    pub const DELAY_MOD_ENV: usize = 25;
    pub const ATTACK_MOD_ENV: usize = 26;
    pub const HOLD_MOD_ENV: usize = 27;
    pub const DECAY_MOD_ENV: usize = 28;
    pub const SUSTAIN_MOD_ENV: usize = 29;
    pub const RELEASE_MOD_ENV: usize = 30;
    pub const KEYNUM_TO_MOD_ENV_HOLD: usize = 31;
    pub const KEYNUM_TO_MOD_ENV_DECAY: usize = 32;
    pub const DELAY_VOL_ENV: usize = 33;
    pub const ATTACK_VOL_ENV: usize = 34;
    pub const HOLD_VOL_ENV: usize = 35;
    pub const DECAY_VOL_ENV: usize = 36;
    pub const SUSTAIN_VOL_ENV: usize = 37;
    pub const RELEASE_VOL_ENV: usize = 38;
    pub const KEYNUM_TO_VOL_ENV_HOLD: usize = 39;
    pub const KEYNUM_TO_VOL_ENV_DECAY: usize = 40;
    pub const INSTRUMENT: usize = 41;
    pub const KEY_RANGE: usize = 43;
    pub const VEL_RANGE: usize = 44;
    pub const STARTLOOP_ADDRS_COARSE_OFFSET: usize = 45;
    pub const KEYNUM: usize = 46;
    pub const VELOCITY: usize = 47;
    pub const INITIAL_ATTENUATION: usize = 48;
    pub const ENDLOOP_ADDRS_COARSE_OFFSET: usize = 50;
    pub const COARSE_TUNE: usize = 51;
    pub const FINE_TUNE: usize = 52;
    pub const SAMPLE_ID: usize = 53;
    pub const SAMPLE_MODES: usize = 54;
    pub const SF1_ROOT_PITCH_CENTS: usize = 55;
    pub const SCALE_TUNING: usize = 56;
    pub const EXCLUSIVE_CLASS: usize = 57;
    pub const OVERRIDING_ROOT_KEY: usize = 58;
    pub const COUNT: usize = 60;
}

// EMU8000 constants used by the conversions (Emu8000Regs.h)
pub const K_RESONANCE_MAX_DB: f64 = 24.0;
pub const K_CCCA_Q_MAX: i32 = 15;
pub const K_ATTEN_DB_PER_STEP: f64 = 0.375;
pub const K_SUSTAIN_DB_PER_STEP: f64 = 0.75;
pub const K_CUTOFF_BASE_CENTS: f64 = 4366.0;
pub const K_CUTOFF_CENTS_STEP: f64 = 29.3843;
pub const K_DELAY_SEC_PER_STEP: f64 = 0.000725;
const K_HOLD_SEC_PER_STEP: f64 = 0.092;
const K_DELAY_NONE: i32 = 0x8000;
const K_LFO_HZ_PER_STEP: f64 = 0.042;
const K_TREMOLO_MAX_DB: f64 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version { Sf1, Sf2 }

#[derive(Clone)]
pub struct GenSet {
    pub value: [i16; gen::COUNT],
    pub present: [bool; gen::COUNT],
}

impl Default for GenSet {
    fn default() -> Self { GenSet { value: [0; gen::COUNT], present: [false; gen::COUNT] } }
}

impl GenSet {
    pub fn set(&mut self, op: usize, v: i16) {
        if op < gen::COUNT { self.value[op] = v; self.present[op] = true; }
    }
    pub fn has(&self, op: usize) -> bool { op < gen::COUNT && self.present[op] }
    pub fn get(&self, op: usize, fallback: i32) -> i32 { if self.has(op) { self.value[op] as i32 } else { fallback } }
    pub fn override_from(&mut self, o: &GenSet) {
        for i in 0..gen::COUNT { if o.present[i] { self.value[i] = o.value[i]; self.present[i] = true; } }
    }
    pub fn fill_from(&mut self, o: &GenSet) {
        for i in 0..gen::COUNT { if o.present[i] && !self.present[i] { self.value[i] = o.value[i]; self.present[i] = true; } }
    }
}

#[derive(Clone, Debug)]
pub struct Sample {
    pub name: String,
    pub start: u32,
    pub end: u32,
    pub loop_start: u32,
    pub loop_end: u32,
    pub sample_rate: u32,
    pub original_key: u8,
    pub correction: i8,
    pub in_rom: bool,
}

impl Default for Sample {
    fn default() -> Self {
        Sample { name: String::new(), start: 0, end: 0, loop_start: 0, loop_end: 0, sample_rate: 44100,
                 original_key: 60, correction: 0, in_rom: false }
    }
}

#[derive(Clone)]
pub struct Zone {
    pub gen: GenSet,
    pub key_lo: i32,
    pub key_hi: i32,
    pub vel_lo: i32,
    pub vel_hi: i32,
    pub sample_id: i32,
    pub instrument: i32,
}

impl Default for Zone {
    fn default() -> Self {
        Zone { gen: GenSet::default(), key_lo: 0, key_hi: 127, vel_lo: 0, vel_hi: 127, sample_id: -1, instrument: -1 }
    }
}

#[derive(Clone, Default)]
pub struct Instrument { pub name: String, pub global: GenSet, pub zones: Vec<Zone> }

#[derive(Clone, Default)]
pub struct Preset { pub name: String, pub bank: i32, pub program: i32, pub global: GenSet, pub zones: Vec<Zone> }

#[derive(Clone)]
pub struct Region { pub sample: usize, pub gen: GenSet, pub sf1_atten_units: i32 }

#[derive(Clone)]
pub struct Bank {
    pub version: Version,
    pub name: String,
    pub rom_name: String,
    pub samples_in_rom: bool,
    pub sample_data: Vec<i16>,
    pub samples: Vec<Sample>,
    pub instruments: Vec<Instrument>,
    pub presets: Vec<Preset>,
}

// --------------------------------------------------------------- little helpers
#[inline] fn rd_u16(b: &[u8], p: usize) -> u16 { if p + 1 < b.len() { u16::from_le_bytes([b[p], b[p + 1]]) } else { 0 } }
#[inline] fn rd_u32(b: &[u8], p: usize) -> u32 {
    if p + 3 < b.len() { u32::from_le_bytes([b[p], b[p + 1], b[p + 2], b[p + 3]]) } else { 0 }
}
fn cstr(b: &[u8], p: usize, max: usize) -> String {
    let end = (p + max).min(b.len());
    if p >= end { return String::new(); }
    let s = &b[p..end];
    let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    let mut out: String = s[..n].iter().map(|&c| c as char).collect(); // Latin-1, never fails
    while out.ends_with(' ') { out.pop(); }
    out
}
#[inline] fn lround(x: f64) -> i64 { x.round() as i64 }
#[inline] fn clamp_s8(v: i32) -> i8 { v.clamp(-128, 127) as i8 }
#[inline] fn clamp_u8(v: i32) -> u8 { v.clamp(0, 255) as u8 }

#[derive(Clone, Copy)]
struct Chunk { offset: usize, size: usize }

/// RIFF walk (first occurrence of every id wins; LIST bodies are descended).
/// Sizes are clamped to the buffer, so a lying header cannot cause OOB reads.
fn walk_chunks(buf: &[u8], mut pos: usize, end: usize, out: &mut HashMap<[u8; 4], Chunk>, depth: u32) {
    if depth > 16 { return; }
    while pos + 8 <= end {
        let id = [buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]];
        let size = rd_u32(buf, pos + 4) as usize;
        let data = pos + 8;
        if data > end { break; }
        if &id == b"LIST" && data + 4 <= end {
            walk_chunks(buf, data + 4, data.saturating_add(size).min(end), out, depth + 1);
        } else {
            out.entry(id).or_insert(Chunk { offset: data, size: size.min(buf.len() - data) });
        }
        pos = match data.checked_add(size).and_then(|x| x.checked_add(size & 1)) { Some(p) => p, None => break };
    }
}

// --------------------------------------------------------- driver unit conversions
fn rate_divisor(index: i32) -> i32 {
    let group = (index >> 4) & 7;
    let m = index & 15;
    if group == 0 { m + 1 } else { (m + 17) << (group - 1) }
}
fn attack_rate_from_ms(ms: f64) -> i32 {
    if ms <= 0.0 { return 0x7F; }
    for r in 1..=0x7F {
        if ms > lround(11878.0 / rate_divisor(r - 1) as f64) as f64 { return r; }
    }
    0x7E
}
const K_ATTACK_DEFAULT_RATE: i32 = 0x7D;
fn decay_rate_from_ms(ms: f64) -> i32 {
    if ms <= 0.0 { return 0x7F; }
    for r in 1..=0x7F {
        if ms > 47513.0 / rate_divisor(r - 1) as f64 { return (r - 1).max(0); }
    }
    0x7F
}
fn hold_from_ms(ms: f64) -> i32 {
    let steps = (ms / (K_HOLD_SEC_PER_STEP * 1000.0)) as i32;
    (127i32.saturating_sub(steps)).clamp(0, 127)
}
fn delay_from_timecents(tc: i32) -> i32 {
    if tc <= -12000 { return K_DELAY_NONE; }
    if tc >= 5484 { return 0; }
    let q = (((tc as i64 + 12516) << 16) / 1200) as i32;
    let value = (0x10000 + (q & 0xFFFF)) >> (16 - (q >> 16));
    let reg = K_DELAY_NONE - value;
    if reg >= 0 { reg } else { 0 }
}
fn delay_from_ms(ms: f64) -> i32 {
    let steps = (ms * 1000.0 / 725.0) as i32;
    (K_DELAY_NONE.saturating_sub(steps)).clamp(0, 0x8000)
}
fn pitch_from_cents(cents: f64) -> i32 {
    let mut v = lround(cents) as i32 + 0x41A0;
    if v < 0 { v = 0; }
    let mut oct = v / 1200;
    if oct > 15 { oct = 15; }
    let rem = v % 1200;
    (oct << 12) | (rem * 3 + (rem * 31) / 75)
}
fn timecents_to_ms(tc: i32) -> f64 { 2.0f64.powf(tc as f64 / 1200.0) * 1000.0 }
fn filter_fc_from_abs_cents(cents: i32) -> i32 {
    (lround((cents as f64 - K_CUTOFF_BASE_CENTS) / K_CUTOFF_CENTS_STEP) as i32).clamp(0, 255)
}


// ------------------------------------------------------------ SBAWE32.MDI import
thread_local! {
    static PREIMAGE: RefCell<HashMap<(u8, i32), BTreeMap<i32, i32>>> = RefCell::new(HashMap::new());
}

/// Smallest x in [lo, hi] with f(x) == target (cached inverse per function id).
fn preimage(id: u8, target: i32, lo: i32, hi: i32, f: fn(i32) -> i32) -> Option<i32> {
    PREIMAGE.with(|c| {
        let mut c = c.borrow_mut();
        let inv = c.entry((id, lo)).or_insert_with(|| {
            let mut m = BTreeMap::new();
            let mut v = hi;
            while v >= lo { m.insert(f(v), v); v -= 1; }
            m
        });
        inv.get(&target).copied()
    })
}

fn mdi_to_sf1(op: usize, raw: u16, out: &mut i16) -> i32 {
    let s = raw as i16 as i32;
    let r = raw as i32;
    let res = match op {
        gen::INITIAL_FILTER_FC => preimage(1, r, 0, 127, |x| (x * 2).clamp(0, 255)),
        gen::MOD_LFO_TO_FILTER_FC | gen::MOD_ENV_TO_FILTER_FC | gen::MOD_LFO_TO_VOLUME =>
            preimage(2, s, -128, 127, |x| clamp_s8(x * 2) as i32),
        gen::FREQ_MOD_LFO | gen::FREQ_VIB_LFO => preimage(3, r & 0xFF, 0, 255, |x| (x * 2) & 0xFF),
        gen::INITIAL_FILTER_Q => preimage(4, r, 0, 127, |x| x >> 3),
        gen::DELAY_MOD_LFO | gen::DELAY_VIB_LFO | gen::DELAY_MOD_ENV | gen::DELAY_VOL_ENV =>
            preimage(5, r, 0, 65535, |x| delay_from_ms(x as f64)),
        gen::ATTACK_MOD_ENV | gen::ATTACK_VOL_ENV => preimage(6, r, 0, 65535, |x| attack_rate_from_ms(x as f64)),
        gen::HOLD_MOD_ENV => preimage(7, r, 0, 65535, |x| hold_from_ms(x as f64)),
        gen::DECAY_MOD_ENV | gen::RELEASE_MOD_ENV | gen::RELEASE_VOL_ENV =>
            preimage(8, r, 0, 65535, |x| decay_rate_from_ms(x as f64)),
        gen::SUSTAIN_MOD_ENV | gen::SUSTAIN_VOL_ENV => preimage(9, r, 0, 255, |x| (x * 4 / 3).clamp(0, 0x7F)),
        _ => Some(s),
    };
    match res {
        Some(v) => { *out = v as i16; 0 }
        None => { *out = s as i16; 1 }
    }
}

fn wr16(o: &mut Vec<u8>, v: u16) { o.extend_from_slice(&v.to_le_bytes()); }
fn wr32(o: &mut Vec<u8>, v: u32) { o.extend_from_slice(&v.to_le_bytes()); }
pub(crate) fn wr_chunk(o: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
    o.extend_from_slice(id);
    wr32(o, body.len() as u32);
    o.extend_from_slice(body);
    if body.len() & 1 != 0 { o.push(0); }
}
fn wr_list(o: &mut Vec<u8>, ty: &[u8; 4], body: &[u8]) {
    let mut b = ty.to_vec();
    b.extend_from_slice(body);
    wr_chunk(o, b"LIST", &b);
}
fn name20(o: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    for i in 0..20 { o.push(if i < b.len() { b[i] } else { 0 }); }
}

/// Rebuild an SF1 RIFF from the tables inside SBAWE32.MDI (driver units are
/// mapped back to SF1 generator values through their exact preimage).
fn build_sbk_from_mdi(d: &[u8], unmapped: &mut i32) -> Result<Vec<u8>, String> {
    let (mut ptab, mut pend) = (0usize, 0usize);
    let mut t = 4usize;
    while t + 4 <= d.len() && pend == 0 {
        if rd_u16(d, t) == 0xFF80 {
            let mut p = t;
            let mut n = 0;
            while p >= 4 && ((rd_u16(d, p - 4) >> 8) == 0 || (rd_u16(d, p - 4) >> 8) == 0x80)
                && (rd_u16(d, p - 4) & 0xFF) < 128 && rd_u16(d, p - 2) < rd_u16(d, p + 2)
            {
                p -= 4;
                n += 1;
            }
            if n > 50 { ptab = p; pend = t; }
        }
        t += 1;
    }
    if pend == 0 { return Err("SBAWE32.MDI: preset table not found".into()); }
    let n_presets = (pend - ptab) / 4;
    let n_pbag = rd_u16(d, pend + 2) as usize;
    let mut pos = pend + 4;
    let mut pbag = vec![0u16; n_pbag + 1];
    for x in pbag.iter_mut() { *x = rd_u16(d, pos); pos += 2; }
    let pgen_at = pos;
    let n_pgen = *pbag.last().unwrap() as usize;
    pos = pgen_at + 3 * n_pgen;
    pos += pos & 1;
    let mut inst = vec![rd_u16(d, pos)];
    pos += 2;
    while pos + 2 <= d.len() && rd_u16(d, pos) >= *inst.last().unwrap() {
        inst.push(rd_u16(d, pos));
        pos += 2;
    }
    let mut ibag = vec![0u16; *inst.last().unwrap() as usize + 1];
    for x in ibag.iter_mut() { *x = rd_u16(d, pos); pos += 2; }
    let igen_at = pos;
    let n_igen = *ibag.last().unwrap() as usize;
    let mut shdr_at = igen_at + 3 * n_igen;
    shdr_at += shdr_at & 1;
    if shdr_at > d.len() || pgen_at + 3 * n_pgen > d.len() { return Err("SBAWE32.MDI: tables exceed the file".into()); }
    let gens = |at: usize, count: usize, max_sample: &mut i32, unmapped: &mut i32| -> Vec<u8> {
        let mut o = Vec::with_capacity(count * 4 + 4);
        for i in 0..count {
            let op = d[at + 3 * i] as usize;
            let raw = rd_u16(d, at + 3 * i + 1);
            let mut v = raw as i16;
            if op != gen::KEY_RANGE && op != gen::VEL_RANGE { *unmapped += mdi_to_sf1(op, raw, &mut v); }
            if op == gen::SAMPLE_ID { *max_sample = (*max_sample).max(raw as i32); }
            wr16(&mut o, op as u16);
            wr16(&mut o, v as u16);
        }
        wr32(&mut o, 0);
        o
    };
    let (mut max_sample, mut dummy) = (-1i32, -1i32);
    let pgen_b = gens(pgen_at, n_pgen, &mut dummy, unmapped);
    let igen_b = gens(igen_at, n_igen, &mut max_sample, unmapped);
    let n_samples = (max_sample + 1) as usize;
    if shdr_at + 16 * n_samples > d.len() { return Err("SBAWE32.MDI: sample table truncated".into()); }
    let (mut phdr_b, mut pbag_b, mut inst_b, mut ibag_b, mut snam_b) = (vec![], vec![], vec![], vec![], vec![]);
    for k in 0..=n_presets {
        let id = if k < n_presets { rd_u16(d, ptab + 4 * k) } else { 0 };
        let bag = if k < n_presets { rd_u16(d, ptab + 4 * k + 2) } else { n_pbag as u16 };
        let nm = if k < n_presets { format!("MDI {}:{}", id >> 8, id & 0xFF) } else { "EOP".into() };
        name20(&mut phdr_b, &nm);
        wr16(&mut phdr_b, id & 0xFF);
        wr16(&mut phdr_b, id >> 8);
        wr16(&mut phdr_b, bag);
        wr32(&mut phdr_b, 0); wr32(&mut phdr_b, 0); wr32(&mut phdr_b, 0);
    }
    for &x in &pbag { wr16(&mut pbag_b, x); wr16(&mut pbag_b, 0); }
    for (i, &x) in inst.iter().enumerate() {
        let nm = if i + 1 < inst.len() { format!("MDI inst {}", i) } else { "EOI".into() };
        name20(&mut inst_b, &nm);
        wr16(&mut inst_b, x);
    }
    for &x in &ibag { wr16(&mut ibag_b, x); wr16(&mut ibag_b, 0); }
    let shdr_b = d[shdr_at..shdr_at + 16 * n_samples].to_vec();
    for i in 0..n_samples { name20(&mut snam_b, &format!("ROM {}", i)); }
    let mut info = vec![];
    let mut ifil = vec![];
    wr16(&mut ifil, 1); wr16(&mut ifil, 0);
    wr_chunk(&mut info, b"ifil", &ifil);
    let mut nm = b"SBAWE32.MDI GM".to_vec();
    nm.push(0);
    wr_chunk(&mut info, b"INAM", &nm);
    let mut sdta = vec![];
    wr_chunk(&mut sdta, b"snam", &snam_b);
    let mut pdta = vec![];
    wr_chunk(&mut pdta, b"phdr", &phdr_b); wr_chunk(&mut pdta, b"pbag", &pbag_b); wr_chunk(&mut pdta, b"pmod", &[0; 10]);
    wr_chunk(&mut pdta, b"pgen", &pgen_b); wr_chunk(&mut pdta, b"inst", &inst_b); wr_chunk(&mut pdta, b"ibag", &ibag_b);
    wr_chunk(&mut pdta, b"imod", &[0; 10]); wr_chunk(&mut pdta, b"igen", &igen_b); wr_chunk(&mut pdta, b"shdr", &shdr_b);
    let mut body = b"sfbk".to_vec();
    wr_list(&mut body, b"INFO", &info);
    wr_list(&mut body, b"sdta", &sdta);
    wr_list(&mut body, b"pdta", &pdta);
    let mut riff = b"RIFF".to_vec();
    wr32(&mut riff, body.len() as u32);
    riff.extend_from_slice(&body);
    Ok(riff)
}

// ------------------------------------------------------------------- loading
const MAX_BANK_BYTES: u64 = 512 * 1024 * 1024;
/// v1.0.2: SBAWE32.MDI is well under 1 MB; the table scan below is O(n^2) on adversarial input.
const MAX_MDI_BYTES: usize = 32 << 20;
/// v1.0.2: budget of zone (bag) visits per bank. Every preset may point at the
/// whole bag table, so a crafted file made loading quadratic in time and memory.
const MAX_ZONE_VISITS: usize = 1_000_000;

pub fn load(path: &str) -> Result<Bank, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Cannot open file: {}: {}", path, e))?;
    if meta.len() > MAX_BANK_BYTES { return Err(format!("{}: file too large", path)); }
    let buf = std::fs::read(path).map_err(|e| format!("Cannot open file: {}: {}", path, e))?;
    load_bytes(buf, path)
}

pub fn load_bytes(mut buf: Vec<u8>, path: &str) -> Result<Bank, String> {
    if buf.len() >= 7 && &buf[..7] == b"AIL3MDI" {
        if buf.len() > MAX_MDI_BYTES { return Err(format!("{path}: MDI file too large")); }
        let mut unmapped = 0;
        let riff = build_sbk_from_mdi(&buf, &mut unmapped)?;
        if unmapped != 0 {
            eprintln!("Warning: {}: {} MDI values without an exact SF1 counterpart", path, unmapped);
        }
        buf = riff;
    }
    if buf.len() < 12 || &buf[..4] != b"RIFF" { return Err("Missing RIFF header".into()); }
    let mut c: HashMap<[u8; 4], Chunk> = HashMap::new();
    let riff_end = buf.len().min(8usize.saturating_add(rd_u32(&buf, 4) as usize));
    walk_chunks(&buf, 12, riff_end, &mut c, 0);
    let need = |id: &[u8; 4]| c.get(id).copied();
    let ifil = need(b"ifil").filter(|x| x.size >= 2).ok_or("Missing chunk ifil")?;
    let major = rd_u16(&buf, ifil.offset);
    let version = if major < 2 { Version::Sf1 } else { Version::Sf2 };
    let name = need(b"INAM").map(|n| cstr(&buf, n.offset, n.size)).unwrap_or_default();
    let rom_name = need(b"irom").map(|n| cstr(&buf, n.offset, n.size)).unwrap_or_default();
    let mut sample_data = Vec::new();
    if let Some(s) = need(b"smpl") {
        sample_data = buf[s.offset..s.offset + (s.size & !1)]
            .chunks_exact(2).map(|w| i16::from_le_bytes([w[0], w[1]])).collect();
    }
    let shdr = need(b"shdr").ok_or("Missing chunk shdr")?;
    let mut samples = Vec::new();
    if version == Version::Sf1 {
        let snam = need(b"snam");
        let count = shdr.size / 16;
        let first_own = (0..count).find(|&i| rd_u32(&buf, shdr.offset + i * 16) == 0).unwrap_or(count);
        let by_position = first_own < count;
        for i in 0..count {
            let p = shdr.offset + i * 16;
            let mut s = Sample {
                start: rd_u32(&buf, p), end: rd_u32(&buf, p + 4),
                loop_start: rd_u32(&buf, p + 8), loop_end: rd_u32(&buf, p + 12), ..Default::default()
            };
            if let Some(sn) = snam { if (i + 1) * 20 <= sn.size { s.name = cstr(&buf, sn.offset + i * 20, 20); } }
            s.in_rom = sample_data.is_empty()
                || if by_position { i < first_own } else { s.name.starts_with('*') };
            samples.push(s);
        }
    } else {
        let count = shdr.size / 46;
        for i in 0..count {
            let p = shdr.offset + i * 46;
            let mut s = Sample {
                name: cstr(&buf, p, 20), start: rd_u32(&buf, p + 20), end: rd_u32(&buf, p + 24),
                loop_start: rd_u32(&buf, p + 28), loop_end: rd_u32(&buf, p + 32), sample_rate: rd_u32(&buf, p + 36),
                original_key: buf[p + 40], correction: buf[p + 41] as i8, in_rom: false,
            };
            let ty = rd_u16(&buf, p + 44);
            s.in_rom = (ty & 0x8000) != 0 || s.name.starts_with('*');
            if s.sample_rate == 0 { s.sample_rate = 44100; }
            samples.push(s);
        }
        if samples.last().map(|s| s.name == "EOS").unwrap_or(false) { samples.pop(); }
    }
    let (Some(pbag), Some(pgen), Some(inst), Some(ibag), Some(igen), Some(phdr)) =
        (need(b"pbag"), need(b"pgen"), need(b"inst"), need(b"ibag"), need(b"igen"), need(b"phdr"))
    else {
        return Err("One of the chunks phdr/pbag/pgen/inst/ibag/igen is missing".into());
    };
    let buf_ref = &buf;
    let visits = std::cell::Cell::new(0usize);
    let read_zones = |bag: Chunk, gn: Chunk, b_first: usize, b_last: usize, terminator: usize,
                      global: &mut GenSet, zones: &mut Vec<Zone>| {
        let n_gen = gn.size / 4;
        let n_bag = bag.size / 4;
        for b in b_first..b_last.min(n_bag.saturating_sub(1)).max(b_first) {
            if b + 1 > n_bag { break; }
            visits.set(visits.get() + 1);
            if visits.get() > MAX_ZONE_VISITS { break; }
            let g0 = rd_u16(buf_ref, bag.offset + b * 4) as usize;
            let g1 = rd_u16(buf_ref, bag.offset + (b + 1) * 4) as usize;
            let mut z = Zone::default();
            let mut has_term = false;
            let mut g = g0;
            while g < g1 && g < n_gen {
                let p = gn.offset + g * 4;
                let op = rd_u16(buf_ref, p) as usize;
                let val = rd_u16(buf_ref, p + 2) as i16;
                if op == gen::KEY_RANGE {
                    let raw = val as u16;
                    z.key_lo = (raw & 0xFF) as i32; z.key_hi = ((raw >> 8) & 0xFF) as i32;
                } else if op == gen::VEL_RANGE {
                    let raw = val as u16;
                    z.vel_lo = (raw & 0xFF) as i32; z.vel_hi = ((raw >> 8) & 0xFF) as i32;
                } else if op == terminator {
                    has_term = true;
                    if terminator == gen::SAMPLE_ID { z.sample_id = val as u16 as i32 } else { z.instrument = val as u16 as i32 }
                }
                z.gen.set(op, val);
                g += 1;
            }
            if !has_term {
                if b == b_first { *global = z.gen; }
                continue;
            }
            zones.push(z);
        }
    };
    let mut instruments = Vec::new();
    let n_inst = inst.size / 22;
    for i in 0..n_inst.saturating_sub(1) {
        let p = inst.offset + i * 22;
        let mut ins = Instrument { name: cstr(&buf, p, 20), ..Default::default() };
        let b0 = rd_u16(&buf, p + 20) as usize;
        let b1 = rd_u16(&buf, p + 22 + 20) as usize;
        read_zones(ibag, igen, b0, b1, gen::SAMPLE_ID, &mut ins.global, &mut ins.zones);
        instruments.push(ins);
    }
    let mut presets = Vec::new();
    let n_preset = phdr.size / 38;
    for i in 0..n_preset.saturating_sub(1) {
        let p = phdr.offset + i * 38;
        let mut pr = Preset {
            name: cstr(&buf, p, 20), program: rd_u16(&buf, p + 20) as i32, bank: rd_u16(&buf, p + 22) as i32,
            ..Default::default()
        };
        let b0 = rd_u16(&buf, p + 24) as usize;
        let b1 = rd_u16(&buf, p + 38 + 24) as usize;
        read_zones(pbag, pgen, b0, b1, gen::INSTRUMENT, &mut pr.global, &mut pr.zones);
        presets.push(pr);
    }
    if visits.get() > MAX_ZONE_VISITS { return Err("bank has an implausible number of zones (corrupt or hostile file)".into()); }
    Ok(Bank { version, name, rom_name, samples_in_rom: false, sample_data, samples, instruments, presets })
}

impl Bank {
    pub fn find_preset(&self, bank: i32, program: i32) -> Option<&Preset> {
        self.presets.iter().find(|p| p.bank == bank && p.program == program)
    }

    /// Regions (instrument zone + preset zone) that play key/velocity.
    pub fn select(&self, bank: i32, program: i32, key: i32, velocity: i32) -> Vec<Region> {
        let mut out = Vec::new();
        let Some(preset) = self.find_preset(bank, program) else { return out };
        for pz in &preset.zones {
            if key < pz.key_lo || key > pz.key_hi || velocity < pz.vel_lo || velocity > pz.vel_hi { continue; }
            if pz.instrument < 0 || pz.instrument as usize >= self.instruments.len() { continue; }
            let ins = &self.instruments[pz.instrument as usize];
            for iz in &ins.zones {
                if key < iz.key_lo || key > iz.key_hi || velocity < iz.vel_lo || velocity > iz.vel_hi { continue; }
                if iz.sample_id < 0 || iz.sample_id as usize >= self.samples.len() { continue; }
                let mut g = ins.global.clone();
                g.override_from(&iz.gen);
                let mut pg = preset.global.clone();
                pg.override_from(&pz.gen);
                let mut sf1_units = -1;
                if self.version == Version::Sf1 {
                    let mut units = 0;
                    let mut any = false;
                    if g.has(gen::INITIAL_ATTENUATION) { units += 127 - g.value[gen::INITIAL_ATTENUATION] as i32; any = true; }
                    if pg.has(gen::INITIAL_ATTENUATION) { units += 127 - pg.value[gen::INITIAL_ATTENUATION] as i32; any = true; }
                    sf1_units = if any { units } else { -1 };
                }
                g.fill_from(&pg);
                out.push(Region { sample: iz.sample_id as usize, gen: g, sf1_atten_units: sf1_units });
            }
        }
        out
    }

    /// True if (bank, program) has a region for every note/velocity (used by
    /// the win95 substitute-voice decision); short-circuits on the first gap.
    pub fn covers_all(&self, bank: i32, program: i32) -> bool {
        for note in 0..128 {
            for vel in 1..128 {
                if self.select(bank, program, note, vel).is_empty() { return false; }
            }
        }
        true
    }
}

/// Register values for one voice (SoundFont::VoiceParams).
#[derive(Clone, Debug)]
pub struct VoiceParams {
    pub ccca: u32,
    pub sample_start: u32,
    pub patch_pan: i32,
    pub psst: u32,
    pub csl: u32,
    pub ip: u16,
    pub ip_cents: i32,
    pub ifatn: u16,
    pub patch_atten_units: u8,
    pub pefe: u16,
    pub fmmod: u16,
    pub tremfrq: u16,
    pub fm2frq2: u16,
    pub envvol: u16,
    pub atkhldv: u16,
    pub dcysusv: u16,
    pub envval: u16,
    pub atkhld: u16,
    pub dcysus: u16,
    pub lfo1val: u16,
    pub lfo2val: u16,
    pub reverb_send: u8,
    pub release_rate: u8,
    pub release_mod_rate: u8,
    pub looping: bool,
    pub sample_end_addr: u32,
    pub loop_end_addr: u32,
}

impl Default for VoiceParams {
    fn default() -> Self {
        VoiceParams {
            ccca: 0, sample_start: 0, patch_pan: 64, psst: 0, csl: 0, ip: 0, ip_cents: 0, ifatn: 0xFF00,
            patch_atten_units: 0, pefe: 0, fmmod: 0, tremfrq: 0, fm2frq2: 0, envvol: 0x8000, atkhldv: 0x7F7F,
            dcysusv: 0x7F00, envval: 0x8000, atkhld: 0x7F7F, dcysus: 0x7F00, lfo1val: 0x8000, lfo2val: 0x8000,
            reverb_send: 0, release_rate: 0, release_mod_rate: 0, looping: true, sample_end_addr: 0, loop_end_addr: 0,
        }
    }
}

/// MakeVoiceParams: generator set -> EMU8000 registers (exact driver rounding).
pub fn make_voice_params(bank: &Bank, region: &Region, key: i32, _velocity: i32,
                         dram_base: u32, rom_pool_base: u32, drv: Driver) -> VoiceParams {
    let mut vp = VoiceParams::default();
    let g = &region.gen;
    let s = &bank.samples[region.sample];
    let sf1 = bank.version == Version::Sf1;
    let in_rom = s.in_rom || bank.samples_in_rom;
    let base = if in_rom { rom_pool_base } else { dram_base };
    let gu = |op: usize| g.get(op, 0) as u32; // int -> unsigned as in C
    let (start, mut loop_start, mut loop_end);
    if sf1 {
        let off = if in_rom { 0 } else { dram_base };
        start = s.start.wrapping_add(off).wrapping_add(gu(gen::START_ADDRS_OFFSET))
            .wrapping_add(32768u32.wrapping_mul(gu(gen::START_ADDRS_COARSE_OFFSET)));
        loop_start = s.loop_start.wrapping_add(off).wrapping_add(gu(gen::STARTLOOP_ADDRS_OFFSET))
            .wrapping_add(32768u32.wrapping_mul(gu(gen::STARTLOOP_ADDRS_COARSE_OFFSET)));
        loop_end = s.loop_end.wrapping_add(off).wrapping_add(gu(gen::ENDLOOP_ADDRS_OFFSET))
            .wrapping_add(32768u32.wrapping_mul(gu(gen::ENDLOOP_ADDRS_COARSE_OFFSET)));
    } else {
        start = base.wrapping_add(s.start).wrapping_add(gu(gen::START_ADDRS_OFFSET))
            .wrapping_add(32768u32.wrapping_mul(gu(gen::START_ADDRS_COARSE_OFFSET))).wrapping_sub(1);
        loop_start = base.wrapping_add(s.loop_start).wrapping_add(gu(gen::STARTLOOP_ADDRS_OFFSET))
            .wrapping_add(32768u32.wrapping_mul(gu(gen::STARTLOOP_ADDRS_COARSE_OFFSET))).wrapping_sub(2);
        loop_end = base.wrapping_add(s.loop_end).wrapping_add(gu(gen::ENDLOOP_ADDRS_OFFSET))
            .wrapping_add(32768u32.wrapping_mul(gu(gen::ENDLOOP_ADDRS_COARSE_OFFSET))).wrapping_sub(3);
    }
    let end_abs = if sf1 && in_rom { s.end } else { base.wrapping_add(s.end) };
    vp.sample_end_addr = end_abs;
    vp.loop_end_addr = loop_end;
    vp.looping = (g.get(gen::SAMPLE_MODES, 0) & 1) != 0;
    if !vp.looping {
        loop_start = end_abs.wrapping_add(4);
        loop_end = end_abs.wrapping_add(8);
    }
    let q = if sf1 {
        g.get(gen::INITIAL_FILTER_Q, 0) >> 3
    } else {
        lround(g.get(gen::INITIAL_FILTER_Q, 0) as f64 / 10.0 / K_RESONANCE_MAX_DB * K_CCCA_Q_MAX as f64) as i32
    }
    .clamp(0, K_CCCA_Q_MAX);
    vp.sample_start = start;
    // (sic) the original uses the default driver's start offset here
    vp.ccca = ((q as u32) << 28) | (start.wrapping_sub(Driver::Win95.start_address_offset() as u32) & 0xFF_FFFF);
    vp.patch_pan = if sf1 {
        g.get(gen::PAN, 64)
    } else {
        (64 + lround(g.get(gen::PAN, 0) as f64 * 127.0 / 1000.0) as i32).clamp(0, 127)
    };
    let pan = 0x17F - 2 * (vp.patch_pan + 64);
    vp.psst = ((clamp_u8(pan) as u32) << 24) | (loop_start & 0xFF_FFFF);
    let chorus = if sf1 { g.get(gen::CHORUS_EFFECTS_SEND, 0) }
                 else { lround(g.get(gen::CHORUS_EFFECTS_SEND, 0) as f64 * 255.0 / 1000.0) as i32 };
    vp.csl = ((clamp_u8(chorus) as u32) << 24) | (loop_end.wrapping_add(vp.looping as u32) & 0xFF_FFFF);
    vp.reverb_send = clamp_u8(if sf1 { g.get(gen::REVERB_EFFECTS_SEND, 28) }
                              else { lround(g.get(gen::REVERB_EFFECTS_SEND, 0) as f64 * 255.0 / 1000.0) as i32 });
    let mut root_key = g.get(gen::OVERRIDING_ROOT_KEY, -1);
    if root_key < 0 { root_key = s.original_key as i32; }
    let mut cents = 0.0f64;
    if sf1 && g.has(gen::SF1_ROOT_PITCH_CENTS) {
        cents = -(g.value[gen::SF1_ROOT_PITCH_CENTS] as f64 - root_key as f64 * 100.0);
    }
    cents += s.correction as f64;
    cents += g.get(gen::COARSE_TUNE, 0) as f64 * 100.0;
    cents += g.get(gen::FINE_TUNE, 0) as f64;
    let mut pitch_cents = (key - root_key) as f64 * 100.0 + cents;
    if g.get(gen::SCALE_TUNING, 100) == 1 { pitch_cents = ((pitch_cents as i32) / 2) as f64; }
    let cents_total = pitch_cents + (s.sample_rate as f64 / 44100.0).log2() * 1200.0;
    vp.ip_cents = cents_total as i32;
    vp.ip = pitch_from_cents(cents_total).clamp(0, 65535) as u16;
    vp.patch_atten_units = if sf1 {
        let dflt = if drv.is_dos_like() { 110 } else { 127 };
        let units = if region.sf1_atten_units >= 0 { region.sf1_atten_units } else { 127 - dflt };
        units.clamp(0, 255) as u8
    } else {
        (lround(g.get(gen::INITIAL_ATTENUATION, 0) as f64 / 10.0 / K_ATTEN_DB_PER_STEP) as i32).clamp(0, 255) as u8
    };
    let cutoff = if !g.has(gen::INITIAL_FILTER_FC) { 255 }
        else if sf1 { (g.value[gen::INITIAL_FILTER_FC] as i32 * 2).clamp(0, 255) }
        else { filter_fc_from_abs_cents(g.value[gen::INITIAL_FILTER_FC] as i32) };
    vp.ifatn = (cutoff << 8) as u16;
    let mod_amount = |op: usize, sf2_scale: f64, sf1_scale: i32| -> u8 {
        if !g.has(op) { return 0; }
        let v = if sf1 { clamp_s8(g.value[op] as i32 * sf1_scale) }
                else { clamp_s8(lround(g.value[op] as f64 / sf2_scale) as i32) };
        v as u8
    };
    let pitch_step = 1200.0 * 1.0 / 127.0;
    let pefe_fc_step = 1200.0 * 6.0 / 127.0;
    let fmmod_fc_step = 1200.0 * 3.0 / 127.0;
    let trem_step = K_TREMOLO_MAX_DB * 10.0 / 127.0;
    vp.pefe = ((mod_amount(gen::MOD_ENV_TO_PITCH, pitch_step, 1) as u16) << 8)
        | mod_amount(gen::MOD_ENV_TO_FILTER_FC, pefe_fc_step, 2) as u16;
    let lfo_freq = |op: usize, sf1_default: i32| -> i32 {
        if sf1 {
            if g.has(op) { (g.value[op] as i32 * 2) & 0xFF } else { sf1_default }
        } else {
            (lround(8.176 * 2.0f64.powf(g.get(op, 0) as f64 / 1200.0) / K_LFO_HZ_PER_STEP) as i32).clamp(0, 255)
        }
    };
    let lfo1 = lfo_freq(gen::FREQ_MOD_LFO, 128);
    let lfo2 = lfo_freq(gen::FREQ_VIB_LFO, 0);
    vp.fmmod = ((mod_amount(gen::MOD_LFO_TO_PITCH, pitch_step, 1) as u16) << 8)
        | mod_amount(gen::MOD_LFO_TO_FILTER_FC, fmmod_fc_step, 2) as u16;
    vp.tremfrq = ((mod_amount(gen::MOD_LFO_TO_VOLUME, trem_step, 2) as u16) << 8) | lfo1 as u16;
    vp.fm2frq2 = ((mod_amount(gen::VIB_LFO_TO_PITCH, pitch_step, 1) as u16) << 8) | lfo2 as u16;
    let time_ms = |op: usize, default_ms: f64| -> f64 {
        if !g.has(op) { return default_ms; }
        if sf1 { g.value[op] as u16 as f64 } else { timecents_to_ms(g.value[op] as i32) }
    };
    let sustain_reg = |op: usize| -> i32 {
        if !g.has(op) { return 0; }
        if sf1 { return (g.value[op] as i32 * 4 / 3).clamp(0, 0x7F); }
        (127 - lround(g.value[op] as f64 / 10.0 / K_SUSTAIN_DB_PER_STEP) as i32).clamp(0, 127)
    };
    let key_scaled = |time_op: usize, key_op: usize, subtract: bool| -> f64 {
        let amount = g.get(key_op, 0);
        if amount == 0 { return time_ms(time_op, 0.0); }
        if sf1 {
            let base = time_ms(time_op, 0.0);
            let delta = ((if subtract { key - 60 } else { 60 - key }) * amount) as f64;
            return 0.0f64.max(if subtract { base - delta } else { base + delta });
        }
        let tc = if g.has(time_op) { g.value[time_op] as i32 } else { -12000 };
        let adj = tc + (if subtract { -(key - 60) } else { 60 - key }) * amount;
        timecents_to_ms(adj)
    };
    let delay_reg = |op: usize| -> u16 {
        if sf1 { delay_from_ms(time_ms(op, 0.0)) as u16 }
        else { delay_from_timecents(if g.has(op) { g.value[op] as i32 } else { -12000 }) as u16 }
    };
    let attack = |op: usize| if g.has(op) { attack_rate_from_ms(time_ms(op, 0.0)) } else { K_ATTACK_DEFAULT_RATE };
    vp.envvol = delay_reg(gen::DELAY_VOL_ENV);
    vp.atkhldv = ((hold_from_ms(key_scaled(gen::HOLD_VOL_ENV, gen::KEYNUM_TO_VOL_ENV_HOLD, false)) << 8)
        | attack(gen::ATTACK_VOL_ENV)) as u16;
    vp.dcysusv = ((sustain_reg(gen::SUSTAIN_VOL_ENV) << 8)
        | decay_rate_from_ms(key_scaled(gen::DECAY_VOL_ENV, gen::KEYNUM_TO_VOL_ENV_DECAY, true))) as u16;
    vp.release_rate = decay_rate_from_ms(time_ms(gen::RELEASE_VOL_ENV, 0.0)) as u8;
    vp.envval = delay_reg(gen::DELAY_MOD_ENV);
    vp.atkhld = ((hold_from_ms(key_scaled(gen::HOLD_MOD_ENV, gen::KEYNUM_TO_MOD_ENV_HOLD, false)) << 8)
        | attack(gen::ATTACK_MOD_ENV)) as u16;
    vp.dcysus = ((sustain_reg(gen::SUSTAIN_MOD_ENV) << 8)
        | decay_rate_from_ms(key_scaled(gen::DECAY_MOD_ENV, gen::KEYNUM_TO_MOD_ENV_DECAY, true))) as u16;
    vp.release_mod_rate = decay_rate_from_ms(time_ms(gen::RELEASE_MOD_ENV, 0.0)) as u8;
    vp.lfo1val = delay_reg(gen::DELAY_MOD_LFO);
    vp.lfo2val = delay_reg(gen::DELAY_VIB_LFO);
    vp
}
