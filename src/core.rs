//! awe32emu_rs v1.0.1 — core.rs
//! Driver-side view of the EMU8000 (port of AWE32Emu `Emu8000Core` as used
//! with the 86Box chip): register mirror, the exact pointer/data port write
//! protocol, power-on init sequence, port trace, and the DRAM staging area.

use crate::chip::{ChipBox, BOX_LATENCY};
use crate::tables::{self, Driver};
use std::fs::File;
use std::io::{BufWriter, Write};

// Port offsets relative to the Sound Blaster base (0x220)
pub const PORT_DATA0: u16 = 0x400;
pub const PORT_DATA0_HI: u16 = 0x402;
pub const PORT_DATA1: u16 = 0x800;
pub const PORT_DATA1_HI: u16 = 0x802;
pub const PORT_DATA3: u16 = 0xC00;
pub const PORT_POINTER: u16 = 0xC02;

// Port indices (Emu8000::Port)
const D0: u16 = 0;
const D0H: u16 = 1;
const D1: u16 = 2;
const D1H: u16 = 3;
const D3: u16 = 4;

const fn make_sel(reg: u16, port: u16, voice: u16) -> u16 { (reg << 12) | ((port + 2) << 9) | (voice & 0x1F) }

/// Register selectors (Emu8000::Reg); OR in the voice number.
#[allow(dead_code)]
pub mod reg {
    use super::*;
    pub const CPF: u16 = make_sel(0, D0, 0);
    pub const PTRX: u16 = make_sel(1, D0, 0);
    pub const CVCF: u16 = make_sel(2, D0, 0);
    pub const VTFT: u16 = make_sel(3, D0, 0);
    pub const UNK0080: u16 = make_sel(4, D0, 0);
    pub const UNK0088: u16 = make_sel(5, D0, 0);
    pub const PSST: u16 = make_sel(6, D0, 0);
    pub const CSL: u16 = make_sel(7, D0, 0);
    pub const CCCA: u16 = make_sel(0, D1, 0);
    pub const HWCF: u16 = make_sel(1, D1, 0);
    pub const INIT1: u16 = make_sel(2, D1, 0);
    pub const INIT3: u16 = make_sel(3, D1, 0);
    pub const ENVVOL: u16 = make_sel(4, D1, 0);
    pub const DCYSUSV: u16 = make_sel(5, D1, 0);
    pub const ENVVAL: u16 = make_sel(6, D1, 0);
    pub const DCYSUS: u16 = make_sel(7, D1, 0);
    pub const HWCF_HI: u16 = make_sel(1, D1H, 0);
    pub const INIT2: u16 = make_sel(2, D1H, 0);
    pub const INIT4: u16 = make_sel(3, D1H, 0);
    pub const ATKHLDV: u16 = make_sel(4, D1H, 0);
    pub const LFO1VAL: u16 = make_sel(5, D1H, 0);
    pub const ATKHLD: u16 = make_sel(6, D1H, 0);
    pub const LFO2VAL: u16 = make_sel(7, D1H, 0);
    pub const IP: u16 = make_sel(0, D3, 0);
    pub const IFATN: u16 = make_sel(1, D3, 0);
    pub const PEFE: u16 = make_sel(2, D3, 0);
    pub const FMMOD: u16 = make_sel(3, D3, 0);
    pub const TREMFRQ: u16 = make_sel(4, D3, 0);
    pub const FM2FRQ2: u16 = make_sel(5, D3, 0);
    pub const UNK6C: u16 = make_sel(6, D3, 0);
}

pub const DCYSUSV_OFF: u16 = 0x0080;
pub const DCYSUSV_RELEASE: u16 = 0x8000;
pub const DRAM_OFFSET: u32 = 0x20_0000;
const HWCF1: u16 = 29;
const HWCF2: u16 = 30;
const HWCF3: u16 = 31;
const HWCF4: u16 = 9;
const HWCF5: u16 = 10;
const HWCF6: u16 = 13;
const HWCF7: u16 = 14;
const SMALR: u16 = 20;
const SMARR: u16 = 21;
const SMALW: u16 = 22;
const SMARW: u16 = 23;
const SMLD: u16 = 26;

#[inline] fn sel_reg(sel: u16) -> usize { ((sel >> 12) & 7) as usize }
#[inline] fn sel_voice(sel: u16) -> usize { (sel & 0x1F) as usize }
#[inline] fn sel_to_pointer(sel: u16) -> u16 { ((sel & 0x7000) >> 7) | (sel & 0x1F) }
#[inline]
fn port_from_sel(sel: u16) -> Option<u16> {
    let ps = (sel >> 9) & 7;
    if !(2..=6).contains(&ps) { None } else { Some(ps - 2) }
}
#[inline]
fn port_offset(p: u16) -> u16 {
    match p { D0 => PORT_DATA0, D0H => PORT_DATA0_HI, D1 => PORT_DATA1, D1H => PORT_DATA1_HI, _ => PORT_DATA3 }
}
#[inline]
fn is_reg32(sel: u16) -> bool {
    match (sel >> 9) & 7 {
        2 => true,                     // Data0
        4 => ((sel >> 12) & 7) <= 1,   // Data1: CCCA, HWCF
        _ => false,
    }
}

/// Minimal mirror of the per-voice state the driver layer asks for.
#[derive(Clone, Copy, Default)]
struct VoiceMirror { engine_on: bool, playing: bool, vol_active: bool }

pub struct Emu8000Core {
    driver: Driver,
    base_port: u16,
    pointer: u16,
    regs: Box<[[[u16; 32]; 8]; 5]>,
    voices: [VoiceMirror; 32],
    wave_counter: u32,
    trace: Option<BufWriter<File>>,
    trace_frames: u64,
    dram: Vec<i16>,
    rom: Vec<i16>,
    chip_rom_raw: Vec<i16>,
    chip: Option<ChipBox>,
    chip_ram_kb: i32,
}

impl Emu8000Core {
    pub fn new() -> Self {
        Emu8000Core {
            driver: Driver::Win95,
            base_port: 0x220,
            pointer: 0,
            regs: Box::new([[[0; 32]; 8]; 5]),
            voices: [VoiceMirror::default(); 32],
            wave_counter: 0,
            trace: None,
            trace_frames: 0,
            dram: Vec::new(),
            rom: Vec::new(),
            chip_rom_raw: Vec::new(),
            chip: None,
            chip_ram_kb: 8192,
        }
    }

    pub fn set_driver(&mut self, d: Driver) { self.driver = d; }
    pub fn driver(&self) -> Driver { self.driver }
    pub fn set_chip_ram_kb(&mut self, kb: i32) { self.chip_ram_kb = kb.clamp(0, 0x7000); }
    pub fn dram(&self) -> &[i16] { &self.dram }
    pub fn dram_mut(&mut self) -> &mut Vec<i16> { &mut self.dram }
    pub fn resize_dram(&mut self, n: usize) { self.dram.clear(); self.dram.resize(n, 0); }
    pub fn load_wave_rom(&mut self, rom: Vec<i16>) { self.rom = rom; }
    pub fn rom(&self) -> &[i16] { &self.rom }
    pub fn set_chip_rom_raw(&mut self, raw: Vec<i16>) { self.chip_rom_raw = raw; }

    /// Switch on the 86Box chip (always used by this port).
    pub fn start_chip(&mut self) {
        self.chip = Some(ChipBox::new(&self.chip_rom_raw, self.chip_ram_kb));
    }
    pub fn chip_latency_frames(&self) -> u32 { BOX_LATENCY }

    /// Copy the staged bank samples into the chip's own DRAM.
    pub fn copy_dram_to_chip(&mut self) -> usize {
        let Some(chip) = self.chip.as_mut() else { return 0 };
        let ram = chip.ram_mut();
        let n = self.dram.len().min(ram.len());
        ram[..n].copy_from_slice(&self.dram[..n]);
        n
    }

    // ------------------------------------------------------------------ trace
    pub fn open_trace(&mut self, path: &str) -> std::io::Result<()> {
        let mut f = BufWriter::new(File::create(path)?);
        writeln!(f, "# EMU8000 port write trace, 44100 Hz timebase")?;
        writeln!(f, "# <frame> <port hex> <value hex>")?;
        self.trace = Some(f);
        self.trace_frames = 0;
        Ok(())
    }
    pub fn close_trace(&mut self) {
        if let Some(mut f) = self.trace.take() { let _ = f.flush(); }
    }

    #[inline] fn rv(&self, p: u16, r: usize, v: usize) -> u16 { self.regs[p as usize][r & 7][v & 31] }

    // -------------------------------------------------------------- port I/O
    pub fn port_out16(&mut self, port: u16, value: u16) {
        if let Some(f) = self.trace.as_mut() {
            let _ = writeln!(f, "{} {:03X} {:04X}", self.trace_frames, port, value);
        }
        if let Some(c) = self.chip.as_mut() { c.port_write(port, value, false); }
        let off = port.wrapping_sub(self.base_port);
        if off == PORT_POINTER { self.pointer = value; return; }
        let p = match off {
            PORT_DATA0 => D0, PORT_DATA0_HI => D0H, PORT_DATA1 => D1, PORT_DATA1_HI => D1H, PORT_DATA3 => D3,
            _ => return,
        };
        let r = ((self.pointer >> 5) & 7) as usize;
        let v = (self.pointer & 0x1F) as usize;
        // a silent IFATN on an idle voice is not mirrored (as in the original)
        if p == D3 && r == 1 && (value & 0xFF) == 0 && !self.voices[v].playing
            && self.rv(D1, 5, v) == DCYSUSV_OFF && self.rv(D3, 0, v) == 0
        {
            return;
        }
        self.regs[p as usize][r][v] = value;
        if r == 1 && v == SMLD as usize && (p == D1 || p == D1H) {
            // sample memory write through SMLD/SMRD: stage into our DRAM
            const DRAM_MAX: usize = 0x100_0000 - DRAM_OFFSET as usize;
            let ptr = if p == D1 { SMALW } else { SMARW } as usize;
            let hi = self.rv(D1H, 1, ptr);
            let mut addr = self.rv(D1, 1, ptr) as u32 | (((hi & 0xFF) as u32) << 16);
            if addr >= DRAM_OFFSET && ((addr - DRAM_OFFSET) as usize) < DRAM_MAX {
                let idx = (addr - DRAM_OFFSET) as usize;
                if idx >= self.dram.len() {
                    let n = DRAM_MAX.min((idx + 1).max(self.dram.len() * 2 + 65536));
                    self.dram.resize(n, 0);
                }
                self.dram[idx] = value as i16;
            }
            addr = (addr + 1) & 0xFF_FFFF;
            self.regs[D1 as usize][1][ptr] = (addr & 0xFFFF) as u16;
            self.regs[D1H as usize][1][ptr] = (hi & 0xFF00) | (addr >> 16) as u16;
        }
        if p == D3 && r == 0 {
            let ratio = 2.0f64.powf((value as f64 - 0xE000 as f64) / 4096.0);
            let full = (ratio * 65536.0 * 65536.0) as u64;
            let target = if value == 0 { 0 } else { (full >> 18).min(0xFFFF) as u16 };
            self.regs[D0H as usize][1][v] = target;
        }
        // voice activity mirror (the part of the own core that IsVoiceActive needs)
        let vm = &mut self.voices[v];
        if p == D1 && r == 5 {
            let was_on = vm.engine_on;
            vm.engine_on = (value & DCYSUSV_OFF) == 0;
            if !vm.engine_on {
                vm.vol_active = false;
                vm.playing = false;
            } else if !was_on {
                vm.playing = true;
                if self.regs[D1H as usize][4][v] & 0x8000 == 0 { vm.vol_active = true; }
            }
        } else if p == D1H && r == 4 && (value & 0x8000) == 0 && vm.engine_on {
            vm.vol_active = true;
        }
    }

    pub fn port_in16(&mut self, port: u16) -> u16 {
        let value = match self.chip.as_mut() { Some(c) => c.port_read(port), None => 0xFFFF };
        if let Some(f) = self.trace.as_mut() {
            let _ = writeln!(f, "R {} {:03X} {:04X}", self.trace_frames, port, value);
        }
        value
    }

    // ------------------------------------------------------------- registers
    pub fn write_reg16(&mut self, sel: u16, value: u16) {
        let Some(p) = port_from_sel(sel) else { return };
        self.port_out16(self.base_port + PORT_POINTER, sel_to_pointer(sel));
        self.port_out16(self.base_port + port_offset(p), value);
    }

    pub fn write_reg32(&mut self, sel: u16, value: u32) {
        let Some(p) = port_from_sel(sel) else { return };
        let hi = match p { D0 => D0H, D1 => D1H, _ => { self.write_reg16(sel, value as u16); return; } };
        self.port_out16(self.base_port + PORT_POINTER, sel_to_pointer(sel));
        self.port_out16(self.base_port + port_offset(p), (value & 0xFFFF) as u16);
        self.port_out16(self.base_port + port_offset(hi), (value >> 16) as u16);
    }

    /// Write a register of a voice (32-bit registers: low then high word).
    pub fn write(&mut self, r: u16, voice: i32, value: u32) {
        let sel = r | (voice as u16 & 0x1F);
        if is_reg32(sel) { self.write_reg32(sel, value) } else { self.write_reg16(sel, value as u16) }
    }

    /// Read through the ports, as the driver does (pointer, lo, hi).
    pub fn read_driver(&mut self, r: u16, voice: i32) -> u32 {
        let sel = r | (voice as u16 & 0x1F);
        let Some(p) = port_from_sel(sel) else { return 0 };
        self.port_out16(self.base_port + PORT_POINTER, sel_to_pointer(sel));
        let lo = self.port_in16(self.base_port + port_offset(p));
        if !is_reg32(sel) { return lo as u32; }
        let hi = if p == D0 { D0H } else { D1H };
        let hw = self.port_in16(self.base_port + port_offset(hi));
        ((hw as u32) << 16) | lo as u32
    }

    /// Mirror value of a register (no port traffic).
    #[allow(dead_code)]
    pub fn read_mirror(&self, r: u16, voice: i32) -> u32 {
        let sel = r | (voice as u16 & 0x1F);
        let Some(p) = port_from_sel(sel) else { return 0 };
        let (rr, v) = (sel_reg(sel), sel_voice(sel));
        if is_reg32(sel) {
            let hi = if p == D0 { D0H } else { D1H };
            ((self.rv(hi, rr, v) as u32) << 16) | self.rv(p, rr, v) as u32
        } else {
            self.rv(p, rr, v) as u32
        }
    }

    pub fn is_voice_active(&self, voice: usize) -> bool {
        voice < 32 && self.voices[voice].vol_active
    }

    fn send_init_array(&mut self, data: &[u16; 128], alt: Option<&[(usize, u16); 8]>) {
        let mut buf = *data;
        if let Some(alt) = alt {
            if self.driver == Driver::Win95 {
                for &(i, v) in alt.iter() { buf[i] = v; }
            }
        }
        for v in 0..32 { self.write(reg::INIT1, v, buf[v as usize] as u32); }
        for v in 0..32 { self.write(reg::INIT2, v, buf[32 + v as usize] as u32); }
        for v in 0..32 { self.write(reg::INIT3, v, buf[64 + v as usize] as u32); }
        for v in 0..32 { self.write(reg::INIT4, v, buf[96 + v as usize] as u32); }
    }

    /// The driver's card initialisation, written through the ports.
    pub fn power_on_init(&mut self) {
        *self.regs = [[[0; 32]; 8]; 5];
        self.voices = [VoiceMirror::default(); 32];
        self.pointer = 0;
        self.wave_counter = 0;
        let hw = |r: u16| make_sel(1, D1, r);
        self.write_reg16(hw(HWCF1), 0x0059);
        self.write_reg16(hw(HWCF2), 0x0020);
        self.write_reg16(hw(HWCF3), 0x0004);
        for v in 0..32 {
            self.write(reg::DCYSUSV, v, DCYSUSV_OFF as u32);
            self.write(reg::ATKHLD, v, 0);
            self.write(reg::DCYSUS, v, 0);
            self.write(reg::IP, v, 0);
            self.write(reg::IFATN, v, 0xFF00);
            self.write(reg::PEFE, v, 0);
            self.write(reg::FMMOD, v, 0);
            self.write(reg::TREMFRQ, v, 0x0018);
            self.write(reg::FM2FRQ2, v, 0x0018);
            self.write(reg::UNK6C, v, 0);
            self.write(reg::LFO2VAL, v, 0);
            self.write(reg::LFO1VAL, v, 0);
            self.write(reg::ATKHLDV, v, 0);
            self.write(reg::ENVVOL, v, 0);
            self.write(reg::ENVVAL, v, 0);
        }
        for v in 0..32 {
            self.write(reg::PTRX, v, 0);
            self.write(reg::VTFT, v, 0x0000_FFFF);
            self.write(reg::PSST, v, 0);
            self.write(reg::CSL, v, 0);
            self.write(reg::CPF, v, 0);
            self.write(reg::CVCF, v, 0x0000_FFFF);
            self.write(reg::CCCA, v, 0);
            self.write(reg::UNK0088, v, 0);
            self.write(reg::UNK0080, v, 0);
        }
        self.write_reg16(hw(SMALR), 0);
        self.write_reg16(hw(SMARR), 0);
        self.write_reg16(hw(SMALW), 0);
        self.write_reg16(hw(SMARR), 0); // (sic) the driver writes SMARR twice
        self.send_init_array(&tables::K_INIT1, None);
        self.send_init_array(&tables::K_INIT2, None);
        self.send_init_array(&tables::K_INIT3, Some(&tables::K_ALT_INIT3_SBAWE));
        self.write_reg32(hw(HWCF4), 0x0000_0000);
        self.write_reg32(hw(HWCF5), 0x0000_0083);
        self.write_reg32(hw(HWCF6), 0x0000_8000);
        self.write_reg32(hw(HWCF7), 0x0000_0000);
        self.send_init_array(&tables::K_INIT4, Some(&tables::K_ALT_INIT4_SBAWE));
        self.write(reg::PSST, 30, 0xFFFF_FFE0);
        self.write(reg::CSL, 30, 0x00FF_FFE8);
        self.write(reg::PTRX, 30, 0x0000_0000);
        self.write(reg::CPF, 30, 0x0000_0000);
        self.write(reg::CCCA, 30, 0x00FF_FFE3);
        self.write(reg::PSST, 31, 0x00FF_FFF0);
        self.write(reg::CSL, 31, 0x00FF_FFF8);
        self.write(reg::PTRX, 31, 0x0000_00FF);
        self.write(reg::CPF, 31, 0x0000_8000);
        self.write(reg::CCCA, 31, 0x00FF_FFF3);
        self.write(reg::PTRX, 30, 0x4828_0000);
        self.write_reg16(hw(28), 0x0000);
        self.write(reg::VTFT, 30, 0x0000_FFFF);
        self.write(reg::VTFT, 31, 0x0000_FFFF);
        self.write_reg16(hw(HWCF3), if self.driver == Driver::Win95 { 0x0006 } else { 0x0004 });
        if self.driver.is_dos_like() {
            for v in 0..32 {
                self.write(reg::DCYSUS, v, 0x807F);
                self.write(reg::DCYSUSV, v, 0x807F);
            }
        }
    }

    // ----------------------------------------------------------------- render
    /// Render `frames` stereo frames of the chip (one-block latency).
    pub fn render_block(&mut self, out: &mut [i16], frames: usize) {
        self.wave_counter = self.wave_counter.wrapping_add(frames as u32);
        self.trace_frames += frames as u64;
        match self.chip.as_mut() {
            Some(c) => {
                for i in 0..frames {
                    let (l, r) = c.render_frame();
                    out[i * 2] = l.clamp(-32768, 32767) as i16;
                    out[i * 2 + 1] = r.clamp(-32768, 32767) as i16;
                }
            }
            None => out[..frames * 2].fill(0),
        }
    }
}
