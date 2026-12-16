// awe32emu_rs v1.0.2 — synth.rs
// Port of Synth.cpp: the AWE32 driver layer (voice allocation, note on/off,
// controllers) for the DOS MDI, SDK and Win95 VxD driver variants.
// All register arithmetic keeps the C integer widths (u16/u32 wrap, i32 trunc).
// SPDX-License-Identifier: GPL-2.0-or-later

/// Largest DRAM staging area: 28 MB of 16-bit samples.
const MAX_STAGED_SAMPLES: usize = 0x7000 * 512 + 0x1000;
use crate::core::{reg, Emu8000Core, DCYSUSV_OFF, DCYSUSV_RELEASE, DRAM_OFFSET};
use crate::soundfont::{self, gen, Bank, Region, Version, VoiceParams, K_ATTEN_DB_PER_STEP};
use crate::tables::{compute_attenuation, velocity_db, volume_target, Driver, K_CHANNEL_VOLUME_DB, K_EXPRESSION_DB};
use std::fs::File;
use std::io::{BufWriter, Write};

const CCCA_ADDR_MASK: u32 = 0x00FF_FFFF;
const LOOP_ADDR_MASK: u32 = 0x00FF_FFFF;
const PAN_SHIFT: u32 = 24;
const CHORUS_SHIFT: u32 = 24;
const REVERB_SHIFT: u32 = 8;
const CCCA_Q_SHIFT: u32 = 28;
const PITCH_UNITY: f64 = 0xE000 as f64;
const PITCH_PER_OCTAVE: f64 = 4096.0;
const NATIVE_RATE: f64 = 44100.0;
const DEFAULT_WAVE_LEN: usize = 64;
const DRAM_RESERVE_DOS: u32 = 50;
const DRAM_RESERVE_WIN95: u32 = 16;
const USABLE_VOICES: usize = 30;
const VXD_VOICES: usize = 32;
const ROM_POOL_BASE: u32 = 495;
const DRUM_BANK: i32 = 128;
const VXD_PAN_STEP_FRAMES: i32 = 227;
/// Hard cap on a wave ROM image (real ROMs are 1 MB); guards against huge files.
const MAX_ROM_BYTES: u64 = 64 << 20;

fn pitch_increment(ip: u16) -> u32 {
    if ip == 0xFFFF { return 0xFFFF; }
    let mut v: u32 = 1u32 << (ip >> 12);
    if ip & 0x800 != 0 { v += v * 0x102E / 0x2710; }
    if ip & 0x400 != 0 { v += v * 0x0764 / 0x2710; }
    if ip & 0x200 != 0 { v += v * 0x0389 / 0x2710; }
    v += v >> 2;
    v.min(0xFFFF)
}

fn pitch_increment_sdk(ip: u16) -> u32 {
    if ip == 0xFFFF { return 0xFFFF; }
    let mut v: i32 = 1i32 << (ip >> 12);
    // 16-bit signed multiply / 10000, as the SDK's 16-bit code does
    let step = |v: &mut i32, k: i32| {
        let prod = (*v as u16 as i16 as i32).wrapping_mul(k);
        *v = v.wrapping_add((prod / 10000) as i16 as i32);
    };
    if ip & 0x800 != 0 { step(&mut v, 0x102E); }
    if ip & 0x400 != 0 { step(&mut v, 0x0764); }
    if ip & 0x200 != 0 { step(&mut v, 0x0389); }
    v = v.wrapping_add(v >> 1);
    if (v as u32) >> 16 != 0 { 0xFFFF } else { v as u32 & 0xFFFF }
}

fn make_dcysusv(sustain: i32, rate: i32) -> u16 { (((sustain & 0x7F) << 8) | (rate & 0x7F)) as u16 }
fn make_atkhld(hold: i32, attack: i32) -> u16 { (((hold & 0x7F) << 8) | (attack & 0x7F)) as u16 }
fn atten_db_to_units(db: f64) -> i32 {
    // std::lround == round half away from zero; saturating cast is safe here
    ((db / K_ATTEN_DB_PER_STEP).round() as i64).clamp(0, 255) as i32
}

fn mdi_add_bend(ip: i32, offset: i32) -> u16 {
    let sum = (ip as u16 as i32) + offset;
    if sum < 0 { return sum as u16; }
    sum.min(0xFFFF) as u16
}

fn sdk_add_bend(ip: i32, offset: i32, note_on: bool) -> u16 {
    let sum = (ip as u16 as i32) + offset;
    if sum > 0xFFFF { return 0xFFFF; }
    if sum < 0 { return if note_on { 0xFFFF } else { 0 }; }
    sum as u16
}

struct LoadedBank { bank: Bank, dram_base: u32 }

#[derive(Clone, Copy)]
struct VoiceAlloc {
    in_use: bool,
    held_by_sustain: bool,
    channel: u8,
    note: u8,
    velocity: u8,
    release_rate: u8,
    release_mod_rate: u8,
    age: u32,
    base_pitch: i32,
    mdi_state: u16,
    mdi_note_end: u32,
    mdi_end_addr: u32,
    mdi_velocity: u8,
    mdi_patch_atten: u8,
    sdk_rom: bool,
    mdi_mod_release: u8,
    mdi_vol_release: u8,
    mdi_fmmod_depth: i8,
    vxd_state: u16,
    vxd_end_addr: u32,
    vxd_rom: bool,
    vxd_patch_pan: u8,
    vxd_pan_target: u8,
    vxd_pan_cur: u8,
    vxd_pan_timer: i32,
    vxd_fmmod_depth: i8,
    vxd_patch_atten: u8,
    vxd_rom_1mgm: bool,
    vxd_note_end: u32,
    vxd_excl_key: u32,
    vxd_excl_class: u8,
}

impl Default for VoiceAlloc {
    fn default() -> Self {
        VoiceAlloc {
            in_use: false, held_by_sustain: false, channel: 0, note: 0, velocity: 0,
            release_rate: 0x40, release_mod_rate: 0, age: 0, base_pitch: 0,
            mdi_state: 0xFFFF, mdi_note_end: 0, mdi_end_addr: 0, mdi_velocity: 0, mdi_patch_atten: 0,
            sdk_rom: false, mdi_mod_release: 0, mdi_vol_release: 0, mdi_fmmod_depth: 0,
            vxd_state: 0xFFE, vxd_end_addr: 0, vxd_rom: false, vxd_patch_pan: 64, vxd_pan_target: 0,
            vxd_pan_cur: 0, vxd_pan_timer: -1, vxd_fmmod_depth: 0, vxd_patch_atten: 0, vxd_rom_1mgm: false,
            vxd_note_end: 0, vxd_excl_key: 0, vxd_excl_class: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct ChannelState {
    program: u8,
    mod_wheel: u8,
    bank_msb: u8,
    #[allow(dead_code)]
    bank_lsb: u8,
    volume: u8,
    expression: u8,
    pan: u8,
    reverb_send: u8,
    chorus_send: u8,
    sustain: bool,
    pitch_bend: i16,
    pitch_bend_range: u8,
    rpn_msb: u8,
    rpn_lsb: u8,
    mdi_mod_div30: u8,
    mdi_pressure_div30: u8,
    vxd_pressure_div30: u8,
    mdi_bend_offset: i16,
    mdi_rpn_mode: bool,
    mdi_rpn_lsb: u8,
    mdi_rpn_msb: u8,
}

impl Default for ChannelState {
    fn default() -> Self {
        ChannelState {
            program: 0, mod_wheel: 0, bank_msb: 0, bank_lsb: 0, volume: 100, expression: 127, pan: 64,
            reverb_send: 0, chorus_send: 0, sustain: false, pitch_bend: 0, pitch_bend_range: 2,
            rpn_msb: 0x7F, rpn_lsb: 0x7F, mdi_mod_div30: 0, mdi_pressure_div30: 0, vxd_pressure_div30: 0,
            mdi_bend_offset: 0, mdi_rpn_mode: false, mdi_rpn_lsb: 0, mdi_rpn_msb: 0,
        }
    }
}

pub struct Synth {
    core: Emu8000Core,
    banks: Vec<LoadedBank>,
    next_dram_base: u32,
    debug_voices: i32,
    note_dump: Option<BufWriter<File>>,
    channel_mask: u16,
    master_volume: i32,
    fallback_start: u32,
    fallback_loop_start: u32,
    fallback_loop_end: u32,
    fallback_unity_hz: f64,
    alloc: [VoiceAlloc; 32],
    channels: [ChannelState; 16],
    age_counter: u32,
}

impl Synth {
    pub fn new() -> Self {
        let mut s = Synth {
            core: Emu8000Core::new(),
            banks: Vec::new(),
            next_dram_base: 0,
            debug_voices: 0,
            note_dump: None,
            channel_mask: 0xFFFF,
            master_volume: 127,
            fallback_start: 0, fallback_loop_start: 0, fallback_loop_end: 0, fallback_unity_hz: 0.0,
            alloc: [VoiceAlloc::default(); 32],
            channels: [ChannelState::default(); 16],
            age_counter: 0,
        };
        s.build_default_waveform();
        s
    }

    pub fn core(&mut self) -> &mut Emu8000Core { &mut self.core }
    pub fn core_ref(&self) -> &Emu8000Core { &self.core }
    pub fn bank_count(&self) -> usize { self.banks.len() }
    pub fn bank_at(&self, i: usize) -> &Bank { &self.banks[i].bank }
    pub fn set_voice_debug(&mut self, n: i32) { self.debug_voices = n; }
    pub fn set_channel_mask(&mut self, m: u16) { self.channel_mask = m; }
    pub fn set_master_volume(&mut self, v: i32) { self.master_volume = v; }
    fn drv(&self) -> Driver { self.core.driver() }
    fn note_voices(&self) -> usize { if self.drv() == Driver::Win95 { VXD_VOICES } else { USABLE_VOICES } }
    fn effective_volume(&self, cc7: i32) -> i32 {
        if self.master_volume >= 127 { cc7 } else { cc7 * self.master_volume / 127 }
    }

    fn build_default_waveform(&mut self) {
        let n = DEFAULT_WAVE_LEN + 8; // a few extra samples for the interpolation
        if self.core.dram().len() < n { self.core.resize_dram(n); }
        let d = self.core.dram_mut();
        for i in 0..n {
            let phase = 2.0 * std::f64::consts::PI * (i % DEFAULT_WAVE_LEN) as f64 / DEFAULT_WAVE_LEN as f64;
            d[i] = (phase.sin() * 30000.0) as i16;
        }
        self.fallback_start = DRAM_OFFSET;
        self.fallback_loop_start = DRAM_OFFSET;
        self.fallback_loop_end = DRAM_OFFSET + DEFAULT_WAVE_LEN as u32;
        self.fallback_unity_hz = NATIVE_RATE / DEFAULT_WAVE_LEN as f64;
    }

    /// Load a raw wave ROM dump (little-endian words). AWE-DUMP images carry
    /// one extra leading word, detected by the "M1GM" tag at words 3/4.
    pub fn load_wave_rom(&mut self, path: &str) -> Result<(), String> {
        let meta = std::fs::metadata(path).map_err(|e| format!("Cannot open ROM: {path}: {e}"))?;
        if meta.len() > MAX_ROM_BYTES { return Err(format!("ROM too large: {path}")); }
        let raw = std::fs::read(path).map_err(|e| format!("Cannot open ROM: {path}: {e}"))?;
        if raw.len() < 2 { return Err(format!("ROM is empty: {path}")); }
        let mut rom: Vec<i16> = raw.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        if rom.len() > 4 && rom[3] as u16 == 0x314D && rom[4] as u16 == 0x474D {
            rom.remove(0);
            rom.push(0);
        }
        self.core.load_wave_rom(rom);
        Ok(())
    }

    /// Load a SoundFont / SBK bank; `midi_bank >= 0` remaps presets of bank 0.
    pub fn load_bank(&mut self, path: &str, samples_in_rom: bool, midi_bank: i32) -> Result<(), String> {
        let mut bank = soundfont::load(path)?;
        bank.samples_in_rom = samples_in_rom;
        if midi_bank >= 0 {
            for p in bank.presets.iter_mut() { if p.bank == 0 { p.bank = midi_bank; } }
        }
        let dos = self.drv().is_dos_like();
        let reserve = if dos { DRAM_RESERVE_DOS } else { DRAM_RESERVE_WIN95 };
        if self.next_dram_base == 0 { self.next_dram_base = DRAM_OFFSET + reserve; }
        let dram_base = self.next_dram_base;
        if !samples_in_rom && !bank.sample_data.is_empty() {
            let offset = (dram_base - DRAM_OFFSET) as usize;
            let needed = offset + bank.sample_data.len() + 8;
            // v1.0.2: the chip has at most 28 MB (14.7 M samples); a bigger staging
            // buffer only wasted memory (several 512 MB banks could exhaust it).
            if needed > MAX_STAGED_SAMPLES { return Err("the bank's sample data does not fit in the chip's 28 MB of sample RAM".into()); }
            let d = self.core.dram_mut();
            if d.len() < needed { d.resize(needed, 0); } // keeps existing contents
            d[offset..offset + bank.sample_data.len()].copy_from_slice(&bank.sample_data);
            if offset == reserve as usize { d[..offset].fill(0); }
            if bank.version == Version::Sf1 {
                // SF1 (SBK) pre-emphasis filter, as the driver applies on upload
                let shift = if dos { 2 } else { 3 };
                let round = (1i32 << shift) - 1;
                let src = &bank.sample_data;
                let count = src.len();
                // v1.0.2: the result for index i does not depend on the sample, so each
                // index is filtered once; overlapping sample headers made this quadratic.
                let mut done = vec![false; count];
                for s in &bank.samples {
                    if s.in_rom || s.end <= s.start { continue; }
                    let (st, en) = (s.start as usize, s.end as usize);
                    let end_excl = if dos { en } else if en >= st + 3 { en - 3 } else { st };
                    let first = st.min(count);
                    let last = end_excl.min(count);
                    for i in first..last {
                        if done[i] { continue; }
                        done[i] = true;
                        let xm = if i > 0 { src[i - 1] as i32 } else { 0 };
                        let xp = if i + 1 < count { src[i + 1] as i32 } else { 0 };
                        let num = 6 * src[i] as i32 - xm - xp;
                        let y = if num >= 0 { num >> shift } else { -((-num + round) >> shift) };
                        d[offset + i] = y.clamp(-32768, 32767) as i16;
                    }
                }
            }
            self.next_dram_base = self.next_dram_base.saturating_add(bank.sample_data.len() as u32 + 8);
        }
        self.banks.push(LoadedBank { bank, dram_base });
        Ok(())
    }

    // ------------------------------------------------------------ allocation
    fn allocate_voice(&mut self) -> usize {
        for i in 0..USABLE_VOICES {
            let a = &self.alloc[i];
            if !a.in_use && !a.held_by_sustain && !self.core.is_voice_active(i) { return i; }
        }
        for i in 0..USABLE_VOICES {
            if !self.alloc[i].in_use && !self.alloc[i].held_by_sustain { return i; }
        }
        let (mut best, mut best_age, mut found_sus) = (0usize, u32::MAX, false);
        for i in 0..USABLE_VOICES {
            let sus = self.alloc[i].held_by_sustain;
            if found_sus && !sus { continue; }
            if !found_sus && sus { found_sus = true; best_age = u32::MAX; }
            if self.alloc[i].age < best_age { best_age = self.alloc[i].age; best = i; }
        }
        self.kill_voice(best);
        best
    }

    fn release_voice(&mut self, v: usize) {
        if self.drv().is_dos_like() { self.note_off_mdi(v); return; }
        let vi = v as i32;
        self.core.write(reg::DCYSUSV, vi, (DCYSUSV_RELEASE | (self.alloc[v].release_rate & 0x7F) as u16) as u32);
        if self.drv() == Driver::Win95 {
            self.core.write(reg::DCYSUS, vi, (DCYSUSV_RELEASE | (self.alloc[v].release_mod_rate & 0x7F) as u16) as u32);
            let end = self.alloc[v].vxd_note_end;
            if end != 0 {
                let csl = self.core.read_driver(reg::CSL, vi);
                self.core.write(reg::CSL, vi, (csl & 0xFF00_0000) | end.wrapping_add(4));
                let psst = self.core.read_driver(reg::PSST, vi);
                self.core.write(reg::PSST, vi, (psst & 0xFF00_0000) | end);
                self.alloc[v].vxd_end_addr = end;
            }
        }
        let a = &mut self.alloc[v];
        a.in_use = false; a.held_by_sustain = false; a.vxd_state = 0xFFE; a.vxd_rom = false;
    }

    fn kill_voice(&mut self, v: usize) {
        self.core.write(reg::DCYSUSV, v as i32, DCYSUSV_OFF as u32);
        let a = &mut self.alloc[v];
        a.in_use = false; a.held_by_sustain = false; a.vxd_state = 0xFFE; a.vxd_rom = false;
    }

    /// True once the voice's current address passed its recorded end address.
    fn passed_end(&mut self, v: usize, end: u32) -> bool {
        end != 0 && (self.core.read_driver(reg::CCCA, v as i32) & CCCA_ADDR_MASK) >= end
    }

    fn allocate_voice_mdi(&mut self, state: u16) -> usize {
        let mut best = u32::MAX;
        let mut chosen = USABLE_VOICES - 1;
        let mut done = false;
        for pass in 0..2 {
            if done { break; }
            let mut v = pass;
            while v < USABLE_VOICES {
                let s = self.alloc[v].mdi_state;
                if s == 0xFFFF || s < 0x1000 {
                    let mut score = self.core.read_driver(reg::VTFT, v as i32) >> 16;
                    if s != 0xFFFF {
                        score += 0x200;
                        if s & 0xFF == 0xFF { score += 0x300; }
                    }
                    if self.core.read_driver(reg::DCYSUSV, v as i32) & DCYSUSV_RELEASE as u32 == 0 { score += 0x1000; }
                    if score <= best {
                        best = score; chosen = v;
                        if score == 0 { done = true; break; }
                    }
                }
                let end = self.alloc[v].mdi_end_addr;
                if self.passed_end(v, end) { chosen = v; done = true; break; }
                v += 2;
            }
        }
        let a = &mut self.alloc[chosen];
        a.mdi_state = state; a.mdi_end_addr = 0; a.in_use = false; a.held_by_sustain = false;
        self.core.write(reg::DCYSUSV, chosen as i32, 0x807F);
        chosen
    }

    fn allocate_voice_sdk(&mut self, state: u16) -> Option<usize> {
        let mut best = u32::MAX;
        let mut chosen: Option<usize> = None;
        let mut done = false;
        for pass in 0..2 {
            if done { break; }
            let mut v = pass;
            while v < USABLE_VOICES {
                let s = self.alloc[v].mdi_state;
                if s == 0xFFFF || s < 0x1000 {
                    let mut score = self.core.read_driver(reg::VTFT, v as i32) >> 16;
                    if s == 0xFFFF {
                        if score == 0 { chosen = Some(v); done = true; break; }
                    } else {
                        score += 0x200;
                        if s & 0xFF == 0xFF { score += 0x300; }
                        else if self.core.read_driver(reg::DCYSUSV, v as i32) & DCYSUSV_RELEASE as u32 == 0 { score += 0x1300; }
                    }
                    if score < best { best = score; chosen = Some(v); }
                }
                let end = self.alloc[v].mdi_end_addr;
                if self.passed_end(v, end) { chosen = Some(v); done = true; break; }
                v += 2;
            }
        }
        let c = chosen?;
        let a = &mut self.alloc[c];
        a.mdi_state = state; a.mdi_end_addr = 0; a.in_use = false; a.held_by_sustain = false;
        self.core.write(reg::DCYSUSV, c as i32, 0x0080);
        self.core.write(reg::VTFT, c as i32, 0x0000_FFFF);
        Some(c)
    }

    fn allocate_voice_vxd(&mut self, state: u16) -> usize {
        let rom_playing = self.alloc[..VXD_VOICES].iter().filter(|a| a.vxd_rom && a.vxd_state != 0xFFE).count();
        let protect_rom = rom_playing <= 2;
        let mut best = u32::MAX;
        let mut cand: Option<usize> = None;
        let mut chosen: Option<usize> = None;
        for pass in 0..3 {
            if chosen.is_some() { break; }
            let mut v = pass;
            while v < VXD_VOICES {
                if protect_rom && self.alloc[v].vxd_rom { v += 3; continue; }
                let s = self.alloc[v].vxd_state;
                if s < 0x2000 {
                    let mut score = self.core.read_driver(reg::VTFT, v as i32) >> 16;
                    let mut take = false;
                    if s == 0xFFE {
                        take = score == 0;
                    } else {
                        score += if s & 0x1000 != 0 { 0x1200 } else { 0x200 };
                        if s & 0xFF == 0xFF { score += 0x300; }
                        else if self.core.read_driver(reg::DCYSUSV, v as i32) & DCYSUSV_RELEASE as u32 == 0 { score += 0x1300; }
                    }
                    if take { chosen = Some(v); break; }
                    if score <= best { best = score; cand = Some(v); }
                }
                let end = self.alloc[v].vxd_end_addr;
                if self.passed_end(v, end) { chosen = Some(v); break; }
                v += 3;
            }
        }
        let c = chosen.or(cand).unwrap_or(0);
        let a = &mut self.alloc[c];
        a.vxd_state = state; a.vxd_end_addr = 0; a.vxd_rom = false; a.in_use = false; a.held_by_sustain = false;
        self.core.write(reg::DCYSUSV, c as i32, 0x00FF);
        c
    }

    // ------------------------------------------------------------ win95 VxD
    fn pan_vxd(&mut self, channel: u8, value: u8) {
        for v in 0..VXD_VOICES {
            if (self.alloc[v].vxd_state >> 8) != channel as u16 { continue; }
            let mut pan = 0x17F - 2 * (self.alloc[v].vxd_patch_pan as i32 + value as i32);
            if pan >= 0xFE { pan = 0xFF } else if pan <= 1 { pan = 0 }
            self.alloc[v].vxd_pan_target = pan as u8;
            self.pan_step_vxd(v);
        }
    }

    fn pan_step_vxd(&mut self, v: usize) {
        self.alloc[v].vxd_pan_timer = -1;
        let a = self.alloc[v];
        if a.vxd_state >= 0x2000 || a.vxd_pan_cur == a.vxd_pan_target { return; }
        let cur = if a.vxd_pan_target > a.vxd_pan_cur { a.vxd_pan_cur.wrapping_add(1) } else { a.vxd_pan_cur.wrapping_sub(1) };
        self.alloc[v].vxd_pan_cur = cur;
        let vi = v as i32;
        let psst = self.core.read_driver(reg::PSST, vi);
        self.core.write(reg::PSST, vi, ((cur as u32) << 24) | (psst & 0x00FF_FFFF));
        let aux = if cur != 0 { ((256 - cur as u32) & 0xFF) as u32 } else { 0xFF };
        let ptrx = self.core.read_driver(reg::PTRX, vi);
        self.core.write(reg::PTRX, vi, (ptrx & 0xFFFF_FF00) | aux);
        if cur != a.vxd_pan_target { self.alloc[v].vxd_pan_timer = VXD_PAN_STEP_FRAMES; }
    }

    fn update_fmmod_vxd(&mut self, channel: u8) {
        let ch = self.channels[channel as usize];
        for v in 0..VXD_VOICES {
            let a = self.alloc[v];
            if (a.vxd_state >> 8) != channel as u16 { continue; }
            let depth = (a.vxd_fmmod_depth as i32 + ch.mod_wheel as i32 / 30 + ch.vxd_pressure_div30 as i32).min(0x7F);
            let fmmod = self.core.read_driver(reg::FMMOD, v as i32) as u16;
            self.core.write(reg::FMMOD, v as i32, ((((depth & 0xFF) << 8) as u16) | (fmmod & 0xFF)) as u32);
        }
    }

    fn update_atten_vxd(&mut self, channel: u8) {
        let ch = self.channels[channel as usize];
        for v in 0..VXD_VOICES {
            let a = self.alloc[v];
            if (a.vxd_state >> 8) != channel as u16 { continue; }
            let mut atten = compute_attenuation(self.effective_volume(ch.volume as i32), a.velocity as i32,
                ch.expression as i32, a.vxd_patch_atten as i32, Driver::Win95);
            if atten < 255 && a.vxd_rom_1mgm { atten = (atten + 16).min(255); }
            let ifatn = self.core.read_driver(reg::IFATN, v as i32) as u16;
            self.core.write(reg::IFATN, v as i32, ((ifatn & 0xFF00) | (atten as u16 & 0xFF)) as u32);
        }
    }

    fn kill_exclusive_vxd(&mut self, key: u32, cls: u8) {
        for v in 0..VXD_VOICES {
            if self.alloc[v].vxd_excl_key != key || self.alloc[v].vxd_excl_class != cls { continue; }
            self.core.write(reg::IFATN, v as i32, 0x00FF);
            self.core.write(reg::DCYSUSV, v as i32, 0x807F);
            let a = &mut self.alloc[v];
            a.in_use = false; a.held_by_sustain = false; a.vxd_state = 0xFFE; a.vxd_rom = false;
            a.vxd_excl_key = 0; a.vxd_excl_class = 0;
        }
    }

    // ------------------------------------------------------------ DOS MDI / SDK
    fn note_off_mdi(&mut self, v: usize) {
        let vi = v as i32;
        self.alloc[v].mdi_state = 0xFF00;
        let (mr, vr, ne) = (self.alloc[v].mdi_mod_release, self.alloc[v].mdi_vol_release, self.alloc[v].mdi_note_end);
        self.core.write(reg::DCYSUS, vi, 0x8000 | mr as u32);
        self.core.write(reg::DCYSUSV, vi, 0x8000 | vr as u32);
        if ne != 0 {
            let csl = self.core.read_driver(reg::CSL, vi);
            self.core.write(reg::CSL, vi, (csl & 0xFF00_0000) | ne.wrapping_add(4));
            let psst = self.core.read_driver(reg::PSST, vi);
            self.core.write(reg::PSST, vi, (psst & 0xFF00_0000) | ne);
            self.alloc[v].mdi_end_addr = ne;
        } else {
            self.alloc[v].mdi_end_addr = 0;
        }
        let a = &mut self.alloc[v];
        a.mdi_state = 0xFFFF; a.in_use = false; a.held_by_sustain = false;
    }

    fn update_atten_mdi(&mut self, channel: u8) {
        let ch = self.channels[channel as usize];
        let vol = self.effective_volume(ch.volume as i32).clamp(0, 127);
        let sdk = self.drv() == Driver::Sdk;
        for v in 0..USABLE_VOICES {
            let a = self.alloc[v];
            if ((a.mdi_state >> 8) & 0x0F) != channel as u16 { continue; }
            let mut atten: i32;
            if vol <= 10 {
                atten = 0xFF;
            } else {
                // 16-bit driver arithmetic: every intermediate wraps to u16
                let db = (velocity_db(a.mdi_velocity as i32, Driver::Dos) + K_CHANNEL_VOLUME_DB[vol as usize] as i32) as u16;
                let patch = (((a.mdi_patch_atten as i32 * 0x19) as u16) / 0x50) as u16;
                let sum = patch.wrapping_add(db);
                atten = (((sum as i32) << 3) as u16 / 3) as i32;
                let e = ch.expression as usize;
                if sdk {
                    if atten > 0xFF { atten = 0xFF; }
                    else if e < 0x7F { atten += (((K_EXPRESSION_DB[e] as i32 * (0x100 - atten)) as u16) >> 7) as i32; }
                    if a.sdk_rom { atten = (atten + 0x10).min(0xFF); }
                } else if atten >= 0xFF {
                    atten = 0xFF;
                } else if e < 0x7F {
                    atten += K_EXPRESSION_DB[e] as i32 * (0xFF - atten) / 0x7F;
                }
            }
            let ifatn = self.core.read_driver(reg::IFATN, v as i32) as u16;
            self.core.write(reg::IFATN, v as i32, ((ifatn & 0xFF00) | (atten as u16 & 0xFF)) as u32);
        }
    }

    fn update_fmmod_mdi(&mut self, channel: u8, value: i32) {
        self.channels[channel as usize].mdi_mod_div30 = (value / 30) as u8;
        let ch = self.channels[channel as usize];
        for v in 0..USABLE_VOICES {
            let a = self.alloc[v];
            let hi = a.mdi_state >> 8;
            if hi == 0xFF || (hi & 0x0F) != channel as u16 { continue; }
            let depth = (ch.mdi_pressure_div30 as i32 + a.mdi_fmmod_depth as i32 + value / 30).min(0x7F);
            let fmmod = self.core.read_driver(reg::FMMOD, v as i32) as u16;
            self.core.write(reg::FMMOD, v as i32, ((fmmod & 0x00FF) | ((depth << 8) as u16 & 0xFF00)) as u32);
        }
    }

    fn pitch_bend_mdi(&mut self, channel: u8, value: i16) {
        let sdk = self.drv() == Driver::Sdk;
        let ch = &mut self.channels[channel as usize];
        ch.pitch_bend = value;
        let range = if ch.pitch_bend_range != 0 { ch.pitch_bend_range as i32 } else { 2 };
        ch.mdi_bend_offset = if sdk {
            ((value as i32 * range) / 24) as i16
        } else {
            let product = (value as i32).wrapping_mul(((range * 0x155) as u16) as i16 as i32);
            (product / 0x2000) as i16
        };
        let off = ch.mdi_bend_offset as i32;
        for v in 0..USABLE_VOICES {
            let a = self.alloc[v];
            let hi = a.mdi_state >> 8;
            if hi == 0xFF || (hi & 0x0F) != channel as u16 { continue; }
            let ip = if sdk { sdk_add_bend(a.base_pitch, off, false) } else { mdi_add_bend(a.base_pitch, off) };
            self.core.write(reg::IP, v as i32, ip as u32);
        }
    }

    fn sustain_mdi(&mut self, channel: u8, value: u8) {
        if value >= 0x40 { self.channels[channel as usize].sustain = true; return; }
        self.channels[channel as usize].sustain = false;
        for v in 0..USABLE_VOICES {
            let s = self.alloc[v].mdi_state;
            if s & 0xFF == 0xFF && (s >> 8) != 0xFF && ((s >> 8) & 0x0F) == channel as u16 { self.note_off_mdi(v); }
        }
    }

    fn all_notes_off_mdi(&mut self, channel: u8, respect_sustain: bool) {
        let hold = respect_sustain && self.channels[channel as usize].sustain;
        for v in 0..USABLE_VOICES {
            let hi = self.alloc[v].mdi_state >> 8;
            if hi == 0xFF || (hi & 0x0F) != channel as u16 { continue; }
            if hold { self.alloc[v].mdi_state |= 0x00FF } else { self.note_off_mdi(v) }
        }
    }

    fn reset_controllers_mdi(&mut self, channel: u8) {
        {
            let ch = &mut self.channels[channel as usize];
            ch.mdi_rpn_mode = false; ch.mdi_rpn_lsb = 0; ch.mdi_rpn_msb = 0; ch.mdi_mod_div30 = 0; ch.mod_wheel = 0;
        }
        self.sustain_mdi(channel, 0);
        self.channels[channel as usize].expression = 0x7F;
        self.update_atten_mdi(channel);
        self.pitch_bend_mdi(channel, 0);
        self.channels[channel as usize].mdi_pressure_div30 = 0;
        let m = self.channels[channel as usize].mdi_mod_div30 as i32 * 30;
        self.update_fmmod_mdi(channel, m);
    }

    fn control_change_mdi(&mut self, channel: u8, controller: u8, value: u8) -> bool {
        let c = channel as usize;
        match controller {
            1 => { self.channels[c].mod_wheel = value; self.update_fmmod_mdi(channel, value as i32); }
            6 => {
                let ch = &mut self.channels[c];
                if ch.mdi_rpn_mode && ch.mdi_rpn_lsb == 0 && ch.mdi_rpn_msb == 0 { ch.pitch_bend_range = value; }
            }
            7 => { self.channels[c].volume = value; self.update_atten_mdi(channel); }
            11 => { self.channels[c].expression = value; self.update_atten_mdi(channel); }
            64 => self.sustain_mdi(channel, value),
            100 => { self.channels[c].mdi_rpn_mode = true; self.channels[c].mdi_rpn_lsb = value; }
            101 => { self.channels[c].mdi_rpn_mode = true; self.channels[c].mdi_rpn_msb = value; }
            120 => self.all_notes_off_mdi(channel, false),
            121 => self.reset_controllers_mdi(channel),
            123 => self.all_notes_off_mdi(channel, true),
            _ => return false,
        }
        true
    }

    // ------------------------------------------------------------ note start
    fn start_layers(&mut self, bi: usize, regions: &[Region], channel: u8, note: u8, velocity: u8, preset_id: u32) {
        let drv = self.drv();
        let vps: Vec<VoiceParams> = {
            let lb = &self.banks[bi];
            regions.iter().map(|r| soundfont::make_voice_params(&lb.bank, r, note as i32, velocity as i32,
                lb.dram_base, ROM_POOL_BASE, drv)).collect()
        };
        if drv.is_dos_like() {
            let sdk = drv == Driver::Sdk;
            // allocate all layers first, then start them (driver order)
            let voices: Vec<Option<usize>> = (0..regions.len())
                .map(|_| if sdk { self.allocate_voice_sdk(0xFFFE) } else { Some(self.allocate_voice_mdi(0xFFFE)) })
                .collect();
            for (i, v) in voices.iter().enumerate() {
                if let Some(v) = *v { self.start_voice(v, channel, note, velocity, &vps[i], Some((bi, &regions[i]))); }
            }
            return;
        }
        let vxd = drv == Driver::Win95;
        let excl_key = ((channel as u32) << 24) | (preset_id & 0xFF_FFFF);
        if vxd {
            for r in regions {
                let cls = r.gen.get(gen::EXCLUSIVE_CLASS, 0) as u8;
                if cls != 0 { self.kill_exclusive_vxd(excl_key, cls); }
            }
        }
        for (i, r) in regions.iter().enumerate() {
            let voice = if vxd { self.allocate_voice_vxd(0xFFFE) } else { self.allocate_voice() };
            self.start_voice(voice, channel, note, velocity, &vps[i], Some((bi, r)));
            if vxd {
                self.alloc[voice].vxd_excl_key = excl_key;
                self.alloc[voice].vxd_excl_class = r.gen.get(gen::EXCLUSIVE_CLASS, 0) as u8;
            }
        }
    }

    fn bank_number_for(&self, channel: u8) -> i32 {
        if channel == 9 { DRUM_BANK } else { self.channels[channel as usize].bank_msb as i32 }
    }

    fn pitch_bend_offset(&self, channel: u8) -> i32 {
        let ch = &self.channels[channel as usize];
        let span = ch.pitch_bend as i64 * ch.pitch_bend_range as i64;
        if self.drv().is_dos_like() { (span * 341 / 8192) as i32 } else { (span * 4096 / (8192 * 12)) as i32 }
    }

    fn start_voice(&mut self, voice: usize, channel: u8, note: u8, velocity: u8, vp: &VoiceParams,
                   src: Option<(usize, &Region)>) {
        let ch = self.channels[channel as usize];
        let drv = self.drv();
        let vi = voice as i32;
        let mut atten = compute_attenuation(self.effective_volume(ch.volume as i32), velocity as i32,
            ch.expression as i32, vp.patch_atten_units as i32, drv);
        let (sample_in_rom, rom_1mgm) = match src {
            Some((bi, r)) => {
                let b = &self.banks[bi].bank;
                let in_rom = b.samples[r.sample].in_rom || b.samples_in_rom;
                (in_rom, b.rom_name == "1MGM")
            }
            None => (false, false),
        };
        if sample_in_rom && ((drv == Driver::Win95 && rom_1mgm) || drv == Driver::Sdk) { atten = (atten + 16).min(255); }
        let mut cutoff = ((vp.ifatn >> 8) & 0xFF) as i32;
        let attack_rate = (vp.atkhldv & 0x7F) as i32;
        if channel != 9 && attack_rate < 0x7D {
            let v = (velocity as i32).max(0x46);
            cutoff = if drv == Driver::Dos { (cutoff * v + 0x40) / 0x7F } else { (cutoff * v + 0xA0) >> 7 };
            cutoff = cutoff.clamp(0, 255);
        }
        let ifatn = ((cutoff << 8) | atten) as u16;
        let mut pan = 0x17F - 2 * (vp.patch_pan + ch.pan as i32);
        if pan >= 0xFE { pan = 0xFF } else if pan < (if drv == Driver::Dos { 0 } else { 2 }) { pan = 0 }
        let psst = ((pan as u32) << PAN_SHIFT) | (vp.psst & LOOP_ADDR_MASK);
        let ch_chorus = ch.chorus_send as i32 * 90 / 100;
        let chorus = (((vp.csl >> CHORUS_SHIFT) & 0xFF) as i32 + ch_chorus).clamp(0, 255);
        let csl = ((chorus as u32) << CHORUS_SHIFT) | (vp.csl & LOOP_ADDR_MASK);
        let ch_reverb = ch.reverb_send as i32 * 90 / 100;
        let reverb = (vp.reverb_send as i32 + ch_reverb).clamp(0, 255);
        let pitch: i32 = match drv {
            Driver::Sdk => sdk_add_bend(vp.ip as i32, ch.mdi_bend_offset as i32, true) as i32,
            Driver::Dos => mdi_add_bend(vp.ip as i32, ch.mdi_bend_offset as i32) as i32,
            Driver::Win95 => (vp.ip as i32 + self.pitch_bend_offset(channel)).clamp(0, 65535),
        };
        let depth8 = ((vp.fmmod >> 8) & 0xFF) as u8 as i8 as i32;
        let mod_depth = if drv.is_dos_like() {
            (depth8 + ch.mdi_mod_div30 as i32 + ch.mdi_pressure_div30 as i32).min(0x7F)
        } else {
            (depth8 + ch.mod_wheel as i32 / 30 + ch.vxd_pressure_div30 as i32).clamp(-128, 0x7F)
        };
        let mut fmmod = (((mod_depth as u8) as u16) << 8) | (vp.fmmod & 0xFF);
        if drv == Driver::Win95 && vp.fmmod & 0x80 != 0 { fmmod |= 0xFF00; }
        let reverb_byte = (reverb.clamp(0, 255) as u32) << REVERB_SHIFT;
        let pan_aux = if drv != Driver::Dos { (256 - pan).clamp(0, 255) as u32 } else { 0 };
        let ccca = (vp.ccca & !CCCA_ADDR_MASK)
            | (vp.sample_start.wrapping_sub(drv.start_address_offset() as u32) & CCCA_ADDR_MASK);
        let c = &mut self.core;
        match drv {
            Driver::Win95 => {
                let vol_instant = vp.atkhldv & 0x7F == 0x7F && vp.envvol >= 0x8000;
                let mod_instant = vp.atkhld & 0x7F == 0x7F && vp.envval >= 0x8000;
                let envvol_reg = if vol_instant { 0xBFFF } else { vp.envvol as u32 };
                let envval_reg = if mod_instant { 0xBFFF } else { vp.envval as u32 };
                let increment = pitch_increment(pitch as u16);
                let filter_target = (cutoff as u32) << 8;
                c.write(reg::DCYSUSV, vi, 0x00FF);
                c.write(reg::VTFT, vi, 0x0000_FFFF);
                c.write(reg::VTFT, vi, 0x0000_FFFF);
                c.write(reg::CVCF, vi, 0x0000_FFFF);
                c.write(reg::ATKHLDV, vi, vp.atkhldv as u32);
                c.write(reg::LFO1VAL, vi, vp.lfo1val as u32);
                c.write(reg::ATKHLD, vi, vp.atkhld as u32);
                c.write(reg::DCYSUS, vi, vp.dcysus as u32);
                c.write(reg::LFO2VAL, vi, vp.lfo2val as u32);
                c.write(reg::IP, vi, pitch as u16 as u32);
                c.write(reg::IFATN, vi, ifatn as u32);
                c.write(reg::PEFE, vi, vp.pefe as u32);
                c.write(reg::FMMOD, vi, fmmod as u32);
                c.write(reg::TREMFRQ, vi, vp.tremfrq as u32);
                c.write(reg::FM2FRQ2, vi, vp.fm2frq2 as u32);
                c.write(reg::ENVVAL, vi, envval_reg);
                c.write(reg::ENVVOL, vi, envvol_reg);
                c.write(reg::PTRX, vi, 0);
                c.write(reg::CPF, vi, 0);
                c.write(reg::PSST, vi, psst);
                c.write(reg::CSL, vi, csl);
                c.write(reg::CCCA, vi, ccca & 0x00FF_FFFF);
                c.write(reg::UNK0088, vi, 0); // Z1
                c.write(reg::UNK0080, vi, 0); // Z2
                c.write(reg::CCCA, vi, ccca);
                let vol_target = if vol_instant { volume_target(atten) as u32 } else { 0 };
                let vtft = (vol_target << 16) | filter_target;
                c.write(reg::VTFT, vi, vtft);
                c.write(reg::CVCF, vi, vtft);
                c.write(reg::PTRX, vi, (increment << 16) | reverb_byte | pan_aux);
                c.write(reg::CPF, vi, increment << 16);
            }
            Driver::Sdk => {
                let vol_instant = vp.atkhldv & 0x7F == 0x7F && vp.envvol >= 0x8000;
                let mod_instant = vp.atkhld & 0x7F == 0x7F && vp.envval >= 0x8000;
                let envvol_reg = if vol_instant { 0xBFFF } else { vp.envvol as u32 };
                let envval_reg = if mod_instant { 0xBFFF } else { vp.envval as u32 };
                let mut target_pitch = pitch as u32 & 0xFFFF;
                let mut filter = cutoff;
                if mod_instant {
                    // instant mod envelope: apply the full PEFE offsets at start (32-bit carry trick)
                    let depth = ((((vp.pefe >> 8) & 0xFF) as u8 as i8 as i16) << 4) as i16;
                    let mut lo = (depth as u16 as u32).wrapping_add(target_pitch);
                    let hi = (if depth < 0 { 0xFFFFu32 } else { 0 }).wrapping_add(lo >> 16);
                    lo &= 0xFFFF;
                    target_pitch = if hi & 0xFFFF != 0 { 0xFFFF } else { lo };
                    filter = (cutoff + (vp.pefe & 0xFF) as u8 as i8 as i32).clamp(0, 255);
                }
                let increment = pitch_increment_sdk(target_pitch as u16);
                let vol_target = if vol_instant { volume_target(atten) as u32 } else { 0 };
                let vtft = (vol_target << 16) | ((filter as u32) << 8);
                c.write(reg::VTFT, vi, 0x0000_FFFF);
                c.write(reg::ATKHLDV, vi, vp.atkhldv as u32);
                c.write(reg::LFO1VAL, vi, vp.lfo1val as u32);
                c.write(reg::ATKHLD, vi, vp.atkhld as u32);
                c.write(reg::DCYSUS, vi, vp.dcysus as u32);
                c.write(reg::LFO2VAL, vi, vp.lfo2val as u32);
                c.write(reg::IP, vi, pitch as u16 as u32);
                c.write(reg::IFATN, vi, ifatn as u32);
                c.write(reg::PEFE, vi, vp.pefe as u32);
                c.write(reg::FMMOD, vi, fmmod as u32);
                c.write(reg::TREMFRQ, vi, vp.tremfrq as u32);
                c.write(reg::FM2FRQ2, vi, vp.fm2frq2 as u32);
                c.write(reg::ENVVAL, vi, envval_reg);
                c.write(reg::ENVVOL, vi, envvol_reg);
                c.write(reg::CVCF, vi, 0x0000_FFFF);
                c.write(reg::PTRX, vi, 0);
                c.write(reg::CPF, vi, 0);
                c.write(reg::PSST, vi, psst);
                c.write(reg::CSL, vi, csl);
                c.write(reg::CCCA, vi, ccca & 0x00FF_FFFF);
                c.write(reg::UNK0088, vi, 0);
                c.write(reg::UNK0080, vi, 0);
                c.write(reg::CCCA, vi, ccca);
                c.write(reg::VTFT, vi, vtft);
                c.write(reg::CVCF, vi, vtft);
                c.write(reg::PTRX, vi, (increment << 16) | reverb_byte | pan_aux);
                c.write(reg::CPF, vi, increment << 16);
            }
            Driver::Dos => {
                c.write(reg::IP, vi, 0xE000);
                c.write(reg::DCYSUSV, vi, DCYSUSV_OFF as u32);
                c.write(reg::VTFT, vi, 0x0000_FFFF);
                c.write(reg::ENVVOL, vi, vp.envvol as u32);
                c.write(reg::ATKHLDV, vi, vp.atkhldv as u32);
                c.write(reg::ENVVAL, vi, vp.envval as u32);
                c.write(reg::ATKHLD, vi, vp.atkhld as u32);
                c.write(reg::DCYSUS, vi, vp.dcysus as u32);
                c.write(reg::IP, vi, pitch as u16 as u32);
                c.write(reg::IFATN, vi, ifatn as u32);
                c.write(reg::LFO1VAL, vi, vp.lfo1val as u32);
                c.write(reg::LFO2VAL, vi, vp.lfo2val as u32);
                c.write(reg::PEFE, vi, vp.pefe as u32);
                c.write(reg::FMMOD, vi, fmmod as u32);
                c.write(reg::TREMFRQ, vi, vp.tremfrq as u32);
                c.write(reg::FM2FRQ2, vi, vp.fm2frq2 as u32);
                let cur = c.read_driver(reg::PTRX, vi);
                c.write(reg::PTRX, vi, (cur & 0xFFFF_00FF) | reverb_byte);
                c.write(reg::PSST, vi, psst);
                c.write(reg::CSL, vi, csl);
                c.write(reg::CCCA, vi, ccca);
            }
        }
        c.write(reg::DCYSUSV, vi, vp.dcysusv as u32); // starts the note

        self.age_counter = self.age_counter.wrapping_add(1);
        let mut a = VoiceAlloc {
            in_use: true, channel, note, velocity,
            release_rate: if vp.release_rate != 0 { vp.release_rate } else { 0x40 },
            release_mod_rate: vp.release_mod_rate, age: self.age_counter, base_pitch: vp.ip as i32,
            ..VoiceAlloc::default()
        };
        // note-off loop opening: only for looped samples with a >= 0x14 word tail
        let note_end = if vp.looping && vp.sample_end_addr.wrapping_sub(vp.loop_end_addr) >= 0x14 {
            vp.sample_end_addr.wrapping_add(4)
        } else { 0 };
        if drv.is_dos_like() {
            a.mdi_state = ((channel as u16) << 8) | note as u16;
            a.mdi_velocity = velocity;
            a.mdi_patch_atten = vp.patch_atten_units;
            a.sdk_rom = sample_in_rom;
            a.mdi_mod_release = vp.release_mod_rate;
            a.mdi_vol_release = vp.release_rate;
            a.mdi_fmmod_depth = ((vp.fmmod >> 8) & 0xFF) as u8 as i8;
            a.mdi_note_end = note_end;
            a.mdi_end_addr = 0;
        } else {
            a.vxd_state = ((channel as u16) << 8) | note as u16;
            a.vxd_rom = sample_in_rom;
            a.vxd_end_addr = if vp.looping { 0 } else { vp.sample_end_addr.wrapping_add(4) };
            a.vxd_patch_pan = vp.patch_pan as u8;
            a.vxd_fmmod_depth = ((vp.fmmod >> 8) & 0xFF) as u8 as i8;
            a.vxd_patch_atten = vp.patch_atten_units;
            a.vxd_rom_1mgm = rom_1mgm && sample_in_rom;
            a.vxd_note_end = note_end;
            a.vxd_pan_target = pan as u8;
            a.vxd_pan_cur = pan as u8;
            a.vxd_pan_timer = -1;
        }
        self.alloc[voice] = a;

        let bend_off = self.pitch_bend_offset(channel);
        if let Some(f) = self.note_dump.as_mut() {
            let _ = writeln!(f, "{},{},{},{},{:04X},{:04X},{:04X},{:04X},{:04X},{:04X},{:04X},{:04X},{:04X},{:04X},{:06X},{:06X},{:06X},{},{},{}",
                channel, note, velocity, voice,
                (vp.ccca >> CCCA_Q_SHIFT) & 0xF, reverb & 0xFF, pan_aux & 0xFF, atten & 0xFF, cutoff & 0xFF,
                vp.envval, vp.atkhld & 0x7F, vp.envvol, vp.atkhldv & 0x7F, (vp.atkhldv >> 8) & 0x7F,
                pitch, ccca & CCCA_ADDR_MASK, vp.csl & LOOP_ADDR_MASK, ch.pitch_bend, ch.pitch_bend_range, bend_off);
        }
        if self.debug_voices > 0 {
            self.debug_voices -= 1;
            let name = match src {
                Some((bi, r)) => self.banks[bi].bank.samples[r.sample].name.clone(),
                None => "(substitute sine)".to_string(),
            };
            crate::say!("  voice {} ch{} prog{} note {} vel {} | {}{} | addr {:x} loop {:x}..{:x} IP {:x} IFATN {:x} ATKHLDV {:x} DCYSUSV {:x}",
                voice, channel, self.channels[channel as usize].program, note, velocity, name,
                if sample_in_rom { " [ROM]" } else { "" }, ccca & CCCA_ADDR_MASK, vp.psst & LOOP_ADDR_MASK,
                vp.csl & LOOP_ADDR_MASK, vp.ip, ifatn, vp.atkhldv, vp.dcysusv);
        }
    }

    fn start_fallback_voice(&mut self, voice: usize, channel: u8, note: u8, velocity: u8) {
        let mut vp = VoiceParams::default();
        vp.sample_start = self.fallback_start;
        vp.ccca = self.fallback_start & CCCA_ADDR_MASK;
        vp.psst = (128u32 << PAN_SHIFT) | (self.fallback_loop_start & LOOP_ADDR_MASK);
        vp.csl = self.fallback_loop_end & LOOP_ADDR_MASK;
        let freq = 440.0 * 2f64.powf((note as i32 - 69) as f64 / 12.0);
        let octaves = (freq / self.fallback_unity_hz).log2();
        vp.ip = (PITCH_UNITY + octaves * PITCH_PER_OCTAVE).clamp(0.0, 65535.0) as u16;
        let vel = (velocity as i32).max(1) as f64 / 127.0;
        vp.ifatn = (0xFF00 | atten_db_to_units(-40.0 * vel.log10())) as u16;
        vp.envvol = 0x8000; vp.atkhldv = make_atkhld(0x7F, 0x7F); vp.dcysusv = make_dcysusv(0x7F, 0);
        vp.envval = 0x8000; vp.atkhld = make_atkhld(0x7F, 0x7F); vp.dcysus = make_dcysusv(0x7F, 0);
        vp.lfo1val = 0x8000; vp.lfo2val = 0x8000;
        vp.release_rate = 0x40;
        self.start_voice(voice, channel, note, velocity, &vp, None);
    }

    // ------------------------------------------------------------ MIDI events
    pub fn note_on(&mut self, channel: u8, note: u8, velocity: u8) {
        if channel >= 16 || note > 127 { return; }
        if (self.channel_mask >> channel) & 1 == 0 { return; }
        if velocity == 0 { self.note_off(channel, note); return; }
        let bank_num = self.bank_number_for(channel);
        let program = self.channels[channel as usize].program as i32;
        let drums = bank_num == DRUM_BANK;
        // lookup chain: requested bank, then standard kit (drums) or bank 0
        let mut chain: Vec<Option<i32>> = vec![Some(bank_num)];
        if drums { chain.push(None); }
        if bank_num != 0 && !drums { chain.push(Some(0)); }
        for entry in chain {
            let (want_bank, want_prog) = match entry { None => (DRUM_BANK, 0), Some(b) => (b, program) };
            for i in (0..self.banks.len()).rev() {
                let regions = self.banks[i].bank.select(want_bank, want_prog, note as i32, velocity as i32);
                if regions.is_empty() { continue; }
                let id = ((i as u32) << 16) | ((want_bank as u32) << 8) | want_prog as u32;
                self.start_layers(i, &regions, channel, note, velocity, id);
                return;
            }
        }
        for i in (0..self.banks.len()).rev() {
            let regions = self.banks[i].bank.select(0, 0, note as i32, velocity as i32);
            if regions.is_empty() { continue; }
            self.start_layers(i, &regions, channel, note, velocity, (i as u32) << 16);
            return;
        }
        let fallback = match self.drv() {
            Driver::Sdk => self.allocate_voice_sdk(0xFFFE),
            Driver::Dos => Some(self.allocate_voice_mdi(0xFFFE)),
            Driver::Win95 => Some(self.allocate_voice()),
        };
        if let Some(v) = fallback { self.start_fallback_voice(v, channel, note, velocity); }
    }

    pub fn note_off(&mut self, channel: u8, note: u8) {
        if channel >= 16 { return; }
        let sus = self.channels[channel as usize].sustain;
        if self.drv().is_dos_like() {
            let key = ((channel as u16) << 8) | note as u16;
            for v in 0..USABLE_VOICES {
                let s = self.alloc[v].mdi_state;
                if (s >> 8) == 0xFF || (s & 0x0FFF) != key { continue; }
                if sus { self.alloc[v].mdi_state |= 0x00FF } else { self.note_off_mdi(v) }
            }
            return;
        }
        for i in 0..self.note_voices() {
            let a = self.alloc[i];
            if !a.in_use || a.held_by_sustain || a.channel != channel || a.note != note { continue; }
            if sus {
                self.alloc[i].held_by_sustain = true;
                self.alloc[i].vxd_state = (a.vxd_state & 0xFF00) | 0xFF;
            } else {
                self.release_voice(i);
            }
        }
    }

    pub fn program_change(&mut self, channel: u8, program: u8) {
        if channel < 16 { self.channels[channel as usize].program = program; }
    }

    pub fn channel_pressure(&mut self, channel: u8, value: u8) {
        if channel >= 16 { return; }
        if self.drv() == Driver::Win95 {
            self.channels[channel as usize].vxd_pressure_div30 = value / 30;
            self.update_fmmod_vxd(channel);
            return;
        }
        if !self.drv().is_dos_like() { return; }
        self.channels[channel as usize].mdi_pressure_div30 = value / 30;
        let m = self.channels[channel as usize].mdi_mod_div30 as i32 * 30;
        self.update_fmmod_mdi(channel, m);
    }

    fn refresh_channel(&mut self, channel: u8) {
        let bend = self.pitch_bend_offset(channel);
        let vxd = self.drv() == Driver::Win95;
        for i in 0..self.note_voices() {
            let a = self.alloc[i];
            if vxd {
                if (a.vxd_state >> 8) != channel as u16 { continue; }
            } else if (!a.in_use && !a.held_by_sustain) || a.channel != channel { continue; }
            let pitch = (a.base_pitch + bend).clamp(0, 65535) as u16;
            self.core.write(reg::IP, i as i32, pitch as u32);
        }
    }

    pub fn control_change(&mut self, channel: u8, controller: u8, value: u8) {
        if channel >= 16 { return; }
        if self.drv().is_dos_like() && self.control_change_mdi(channel, controller, value) { return; }
        let win95 = self.drv() == Driver::Win95;
        let c = channel as usize;
        match controller {
            0 => self.channels[c].bank_msb = value,
            1 => { self.channels[c].mod_wheel = value; if win95 { self.update_fmmod_vxd(channel) } }
            32 => self.channels[c].bank_lsb = value,
            7 => { self.channels[c].volume = value; if win95 { self.update_atten_vxd(channel) } }
            10 => {
                if win95 && self.channels[c].pan != value {
                    self.channels[c].pan = value;
                    self.pan_vxd(channel, value);
                }
                self.channels[c].pan = value;
            }
            11 => { self.channels[c].expression = value; if win95 { self.update_atten_vxd(channel) } }
            91 => self.channels[c].reverb_send = value,
            93 => self.channels[c].chorus_send = value,
            101 => self.channels[c].rpn_msb = value,
            100 => self.channels[c].rpn_lsb = value,
            6 => if self.channels[c].rpn_msb == 0 && self.channels[c].rpn_lsb == 0 { self.channels[c].pitch_bend_range = value },
            64 => {
                let was_on = self.channels[c].sustain;
                self.channels[c].sustain = value >= 64;
                if was_on && !self.channels[c].sustain {
                    for i in 0..self.note_voices() {
                        if self.alloc[i].held_by_sustain && self.alloc[i].channel == channel { self.release_voice(i); }
                    }
                }
            }
            121 => {
                if !win95 { return; }
                self.channels[c].mod_wheel = 0;
                self.control_change(channel, 64, 0);
                self.control_change(channel, 11, 127);
                self.pitch_bend(channel, 0);
                self.channel_pressure(channel, 0);
            }
            120 => for i in 0..self.note_voices() { if self.alloc[i].channel == channel { self.kill_voice(i) } },
            123 => for i in 0..self.note_voices() {
                if self.alloc[i].in_use && self.alloc[i].channel == channel { self.release_voice(i) }
            },
            _ => {}
        }
    }

    pub fn pitch_bend(&mut self, channel: u8, value: i16) {
        if channel >= 16 { return; }
        if self.drv().is_dos_like() { self.pitch_bend_mdi(channel, value); return; }
        self.channels[channel as usize].pitch_bend = value;
        self.refresh_channel(channel);
    }

    /// Win95 only: true when no loaded bank covers bank 0 / program 0
    /// completely, so some notes may use the substitute (test-sine) voice.
    /// Audio still comes from the 86Box chip, exactly as in the C build
    /// (its float core there only tracks voice state for allocation).
    pub fn substitute_voice_possible(&self) -> bool {
        if self.drv() != Driver::Win95 { return false; }
        !self.banks.iter().any(|lb| lb.bank.covers_all(0, 0))
    }

    pub fn render_block(&mut self, out: &mut [i16], frames: usize) {
        if self.drv() == Driver::Win95 {
            for v in 0..VXD_VOICES {
                if self.alloc[v].vxd_pan_timer < 0 { continue; }
                self.alloc[v].vxd_pan_timer -= frames as i32;
                if self.alloc[v].vxd_pan_timer <= 0 { self.pan_step_vxd(v); }
            }
        }
        self.core.render_block(out, frames);
    }

    pub fn open_note_dump(&mut self, path: &str) -> std::io::Result<()> {
        self.close_note_dump();
        let mut f = BufWriter::new(File::create(path)?);
        writeln!(f, "ch,note,vel,voice,Q,reverb,panAux,atten,cutoff,envvalDelay,modAttack,envvolDelay,volAttack,volHold,ip,ccca,loopEnd,bend,bendRange,bendOffset")?;
        self.note_dump = Some(f);
        Ok(())
    }

    pub fn close_note_dump(&mut self) {
        if let Some(mut f) = self.note_dump.take() { let _ = f.flush(); }
    }
}

impl Drop for Synth {
    fn drop(&mut self) { self.close_note_dump(); }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pitch_increment_unity() {
        // 0xE000 = unity at 44.1 kHz -> 1<<14 * 1.25
        assert_eq!(pitch_increment(0xE000), 0xFFFF.min((1u32 << 14) + (1 << 12)));
        assert_eq!(pitch_increment(0xFFFF), 0xFFFF);
    }
    #[test]
    fn add_bend_edges() {
        assert_eq!(mdi_add_bend(0xFFF0, 0x100), 0xFFFF);
        assert_eq!(sdk_add_bend(5, -10, true), 0xFFFF);
        assert_eq!(sdk_add_bend(5, -10, false), 0);
    }
}
