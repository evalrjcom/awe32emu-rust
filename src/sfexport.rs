//! awe32emu_rs v1.0.0 — sfexport.rs
//! Export of the loaded banks (later banks override (bank, program)) as one
//! SoundFont 2.01 file with the wave ROM samples baked in.
//! Port of AWE32Emu `SoundFontExport.cpp`.

use crate::soundfont::{gen, wr_chunk, Bank, Version, K_ATTEN_DB_PER_STEP, K_CCCA_Q_MAX, K_CUTOFF_BASE_CENTS,
                       K_CUTOFF_CENTS_STEP, K_DELAY_SEC_PER_STEP, K_RESONANCE_MAX_DB, K_SUSTAIN_DB_PER_STEP};
use std::collections::BTreeMap;

#[inline] fn lround(x: f64) -> i64 { x.round() as i64 }

fn ms_to_timecents(ms: f64) -> i16 {
    if ms <= 0.0 { return -12000; }
    lround(1200.0 * (ms / 1000.0).log2()).clamp(-12000, 8000) as i16
}
fn is_time_gen(op: usize) -> bool {
    matches!(op, gen::DELAY_MOD_LFO | gen::DELAY_VIB_LFO | gen::DELAY_MOD_ENV | gen::ATTACK_MOD_ENV
        | gen::HOLD_MOD_ENV | gen::DECAY_MOD_ENV | gen::RELEASE_MOD_ENV | gen::DELAY_VOL_ENV
        | gen::ATTACK_VOL_ENV | gen::HOLD_VOL_ENV | gen::DECAY_VOL_ENV | gen::RELEASE_VOL_ENV)
}

/// SF1 generator units to SF2 units; None = not exported directly.
fn convert_gen(op: usize, v: i16, ver: Version) -> Option<i16> {
    if ver == Version::Sf2 { return Some(v); }
    let v = v as i32;
    Some(match op {
        gen::INITIAL_FILTER_FC => lround(K_CUTOFF_BASE_CENTS + (v * 2).clamp(0, 255) as f64 * K_CUTOFF_CENTS_STEP) as i16,
        gen::INITIAL_FILTER_Q => {
            let q = (v >> 3).clamp(0, K_CCCA_Q_MAX);
            lround(q as f64 * K_RESONANCE_MAX_DB * 10.0 / K_CCCA_Q_MAX as f64) as i16
        }
        gen::INITIAL_ATTENUATION => lround((127 - v).clamp(0, 255) as f64 * K_ATTEN_DB_PER_STEP * 10.0) as i16,
        gen::SUSTAIN_VOL_ENV | gen::SUSTAIN_MOD_ENV => {
            let reg = (v * 4 / 3).clamp(0, 0x7F);
            lround((0x7F - reg) as f64 * K_SUSTAIN_DB_PER_STEP * 10.0) as i16
        }
        gen::SCALE_TUNING => if v == 1 { 50 } else { 100 },
        gen::PAN => lround((v - 64) as f64 * 1000.0 / 127.0) as i16,
        gen::REVERB_EFFECTS_SEND | gen::CHORUS_EFFECTS_SEND =>
            lround(v.clamp(0, 255) as f64 * 1000.0 / 255.0).clamp(0, 1000) as i16,
        gen::SF1_ROOT_PITCH_CENTS => return None,
        _ if is_time_gen(op) => ms_to_timecents(v as f64),
        _ => v as i16,
    })
}

#[allow(dead_code)]
fn sf1_delay_to_timecents(v: i32) -> i16 { ms_to_timecents(v as f64 * K_DELAY_SEC_PER_STEP * 1000.0) }

struct Buf(Vec<u8>);
impl Buf {
    fn u8(&mut self, v: u8) { self.0.push(v) }
    fn u16(&mut self, v: u16) { self.0.extend_from_slice(&v.to_le_bytes()) }
    fn u32(&mut self, v: u32) { self.0.extend_from_slice(&v.to_le_bytes()) }
    fn name20(&mut self, s: &str) {
        let b = s.as_bytes();
        for i in 0..20 { self.0.push(if i < b.len().min(19) { b[i] } else { 0 }); }
    }
    fn len(&self) -> usize { self.0.len() }
}

pub struct ExportStats { pub presets: usize, pub instruments: usize, pub samples: usize, pub points: usize }

pub fn export_sf2(banks: &[&Bank], rom: &[i16], path: &str, name: &str) -> Result<ExportStats, String> {
    if banks.is_empty() { return Err("no bank to export".into()); }
    // (bank, program) -> (bank index, preset index); later banks win
    let mut chosen: BTreeMap<(i32, i32), (usize, usize)> = BTreeMap::new();
    for (bi, b) in banks.iter().enumerate() {
        for (pi, p) in b.presets.iter().enumerate() { chosen.insert((p.bank, p.program), (bi, pi)); }
    }
    if chosen.is_empty() { return Err("the banks contain no preset".into()); }
    let mut out_samples: Vec<(usize, usize)> = Vec::new();
    let mut sample_index: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut out_instr: Vec<(usize, usize)> = Vec::new();
    let mut instr_index: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    for &(bi, pi) in chosen.values() {
        let b = banks[bi];
        for pz in &b.presets[pi].zones {
            if pz.instrument < 0 || pz.instrument as usize >= b.instruments.len() { continue; }
            let key = (bi, pz.instrument as usize);
            if instr_index.contains_key(&key) { continue; }
            instr_index.insert(key, out_instr.len());
            out_instr.push(key);
            for iz in &b.instruments[key.1].zones {
                if iz.sample_id < 0 || iz.sample_id as usize >= b.samples.len() { continue; }
                let sk = (bi, iz.sample_id as usize);
                if sample_index.contains_key(&sk) { continue; }
                sample_index.insert(sk, out_samples.len());
                out_samples.push(sk);
            }
        }
    }
    let mut smpl: Vec<i16> = Vec::new();
    let mut out_pos = vec![[0u32; 4]; out_samples.len()];
    for (i, &(bi, si)) in out_samples.iter().enumerate() {
        let b = banks[bi];
        let s = &b.samples[si];
        let in_rom = s.in_rom || b.samples_in_rom;
        let src: &[i16] = if in_rom {
            if rom.is_empty() { return Err("the bank refers to the wave ROM, but no ROM was loaded (--rom)".into()); }
            rom
        } else {
            &b.sample_data
        };
        let st = s.start as usize;
        if st >= src.len() { continue; }
        let avail = (s.end as usize).min(src.len()).saturating_sub(st);
        let base = smpl.len() as u32;
        smpl.extend_from_slice(&src[st..st + avail]);
        let ls = s.loop_start.saturating_sub(s.start).min(avail as u32);
        let le = s.loop_end.saturating_sub(s.start).min(avail as u32);
        let ls = if s.loop_start >= s.start { ls } else { 0 };
        let le = if s.loop_end >= s.start { le } else { 0 };
        out_pos[i] = [base, base + avail as u32, base + ls, base + le];
        smpl.extend(std::iter::repeat(0).take(46)); // mandatory SF2 padding
    }
    let (mut phdr, mut pbag, mut pmod, mut pgen) = (Buf(vec![]), Buf(vec![]), Buf(vec![]), Buf(vec![]));
    let (mut inst, mut ibag, mut imod, mut igen, mut shdr) = (Buf(vec![]), Buf(vec![]), Buf(vec![]), Buf(vec![]), Buf(vec![]));
    let write_zone_gens = |gens: &mut Buf, bi: usize, z: &crate::soundfont::Zone, is_preset: bool| {
        let b = banks[bi];
        if z.key_lo != 0 || z.key_hi != 127 {
            gens.u16(gen::KEY_RANGE as u16); gens.u8(z.key_lo as u8); gens.u8(z.key_hi as u8);
        }
        if z.vel_lo != 0 || z.vel_hi != 127 {
            gens.u16(gen::VEL_RANGE as u16); gens.u8(z.vel_lo as u8); gens.u8(z.vel_hi as u8);
        }
        for op in 0..gen::COUNT {
            if !z.gen.has(op) || matches!(op, gen::KEY_RANGE | gen::VEL_RANGE | gen::INSTRUMENT | gen::SAMPLE_ID) { continue; }
            if let Some(v) = convert_gen(op, z.gen.value[op], b.version) {
                gens.u16(op as u16);
                gens.u16(v as u16);
            }
        }
        if is_preset {
            if let Some(&ix) = instr_index.get(&(bi, z.instrument.max(0) as usize)) {
                gens.u16(gen::INSTRUMENT as u16); gens.u16(ix as u16);
            }
        } else if let Some(&ix) = sample_index.get(&(bi, z.sample_id.max(0) as usize)) {
            gens.u16(gen::SAMPLE_ID as u16); gens.u16(ix as u16);
        }
    };
    for &(bi, pi) in chosen.values() {
        let p = &banks[bi].presets[pi];
        phdr.name20(if p.name.is_empty() { "preset" } else { &p.name });
        phdr.u16(p.program as u16);
        phdr.u16(p.bank as u16);
        phdr.u16((pbag.len() / 4) as u16);
        phdr.u32(0); phdr.u32(0); phdr.u32(0);
        for z in &p.zones {
            pbag.u16((pgen.len() / 4) as u16);
            pbag.u16((pmod.len() / 10) as u16);
            write_zone_gens(&mut pgen, bi, z, true);
        }
    }
    phdr.name20("EOP"); phdr.u16(0); phdr.u16(0); phdr.u16((pbag.len() / 4) as u16);
    phdr.u32(0); phdr.u32(0); phdr.u32(0);
    pbag.u16((pgen.len() / 4) as u16); pbag.u16((pmod.len() / 10) as u16);
    pgen.u32(0);
    for _ in 0..5 { pmod.u16(0); }
    for &(bi, ii) in &out_instr {
        let ins = &banks[bi].instruments[ii];
        inst.name20(if ins.name.is_empty() { "instr" } else { &ins.name });
        inst.u16((ibag.len() / 4) as u16);
        for z in &ins.zones {
            ibag.u16((igen.len() / 4) as u16);
            ibag.u16((imod.len() / 10) as u16);
            write_zone_gens(&mut igen, bi, z, false);
        }
    }
    inst.name20("EOI"); inst.u16((ibag.len() / 4) as u16);
    ibag.u16((igen.len() / 4) as u16); ibag.u16((imod.len() / 10) as u16);
    igen.u32(0);
    for _ in 0..5 { imod.u16(0); }
    for (i, &(bi, si)) in out_samples.iter().enumerate() {
        let s = &banks[bi].samples[si];
        let sf1 = banks[bi].version == Version::Sf1;
        let nm = if s.name.is_empty() { "sample" } else { s.name.strip_prefix('*').unwrap_or(&s.name) };
        shdr.name20(nm);
        shdr.u32(out_pos[i][0] + sf1 as u32);
        shdr.u32(out_pos[i][1]);
        shdr.u32(out_pos[i][2] + if sf1 { 2 } else { 0 });
        shdr.u32(out_pos[i][3] + if sf1 { 3 } else { 0 });
        shdr.u32(if s.sample_rate != 0 { s.sample_rate } else { 44100 });
        shdr.u8(s.original_key);
        shdr.u8(s.correction as u8);
        shdr.u16(0);
        shdr.u16(1); // mono sample: the ROM is baked in
    }
    shdr.name20("EOS");
    for _ in 0..5 { shdr.u32(0); }
    shdr.u8(0); shdr.u8(0); shdr.u16(0); shdr.u16(0);

    let mut info = Vec::new();
    info.extend_from_slice(b"ifil"); info.extend_from_slice(&4u32.to_le_bytes());
    info.extend_from_slice(&2u16.to_le_bytes()); info.extend_from_slice(&1u16.to_le_bytes());
    wr_chunk(&mut info, b"isng", b"EMU8000\0");
    let mut n = if name.is_empty() { "AWE32Emu export".as_bytes().to_vec() } else { name.as_bytes().to_vec() };
    if n.len() & 1 != 0 { n.push(0); }
    n.push(0);
    wr_chunk(&mut info, b"INAM", &n);
    let mut sdta = Vec::new();
    let raw: Vec<u8> = smpl.iter().flat_map(|s| s.to_le_bytes()).collect();
    wr_chunk(&mut sdta, b"smpl", &raw);
    let mut pdta = Vec::new();
    for (id, b) in [(b"phdr", &phdr), (b"pbag", &pbag), (b"pmod", &pmod), (b"pgen", &pgen), (b"inst", &inst),
                    (b"ibag", &ibag), (b"imod", &imod), (b"igen", &igen), (b"shdr", &shdr)] {
        wr_chunk(&mut pdta, id, &b.0);
    }
    let mut body = b"sfbk".to_vec();
    for (ty, b) in [(b"INFO", &info), (b"sdta", &sdta), (b"pdta", &pdta)] {
        body.extend_from_slice(b"LIST");
        body.extend_from_slice(&((b.len() + 4) as u32).to_le_bytes());
        body.extend_from_slice(ty);
        body.extend_from_slice(b);
    }
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&(body.len() as u32).to_le_bytes());
    file.extend_from_slice(&body);
    std::fs::write(path, &file).map_err(|e| format!("cannot write '{}': {}", path, e))?;
    Ok(ExportStats { presets: chosen.len(), instruments: out_instr.len(), samples: out_samples.len(), points: smpl.len() })
}
