//! awe32emu_rs v1.0.0 — chip.rs
//! EMU8000 core: Rust port of 86Box `snd_emu8k.c` with the AWE32Emu
//! corrections (FILTER_CHAMBERLIN, RESAMPLER_BSPLINE4, REVERB_FITTED).
//! GPL-2.0-or-later (derived from 86Box and AWE32Emu).
//!
//! Bit-exactness notes: every C expression keeps its evaluation order and
//! types (f32 vs f64, i32 wrapping, truncating casts) so the output matches
//! the reference C build sample for sample.

use std::sync::OnceLock;

pub const WTBUFLEN: usize = 44100 / 45; // 980 frames per block
const MEM_MASK: u32 = 0xFF_FFFF;
const RAM_START: u32 = 0x20_0000;
const FM_ADDR: u32 = 0xFF_FFE0;
const LFOCHORUS_SIZE: i32 = 0x4000;
const OVERSHOOT_STEP: i32 = 2205;

const ENV_STOPPED: i32 = 0;
const ENV_DELAY: i32 = 1;
const ENV_ATTACK: i32 = 2;
const ENV_HOLD: i32 = 3;
const ENV_SUSTAIN: i32 = 5;
const ENV_RAMP_DOWN: i32 = 7;
const ENV_RAMP_UP: i32 = 8;

/// C `(int32_t)` of a double on x86-64 (cvttsd2si): truncation, and the
/// "integer indefinite" 0x80000000 for NaN / out of range (Rust would saturate).
#[inline(always)]
fn d2i(x: f64) -> i32 {
    if x.is_nan() || x >= 2147483648.0 || x <= -2147483649.0 { i32::MIN } else { x as i32 }
}
#[inline(always)]
fn f2i(x: f32) -> i32 {
    if x.is_nan() || x >= 2147483648.0 || x < -2147483648.0 { i32::MIN } else { x as i32 }
}
/// emu8k_lrint: cvtsd2si with the default rounding mode = ties to even.
#[inline(always)]
fn lrint32(x: f64) -> i32 {
    if x >= -2147483648.0 && x < 2147483647.5 { x.round_ties_even() as i32 } else { i32::MIN }
}

// ---------------------------------------------------------------------------
// Static tables (built once, shared by every chip instance)
// ---------------------------------------------------------------------------
struct Tables {
    freqtable: Vec<i64>,
    attentable: [i32; 256],
    db_to_vol: Vec<i32>, // 65537
    amp_to_db: Vec<i32>, // 65537
    attack_to_samples: [i32; 128],
    decay: [i32; 128],
    lfotable: Vec<i32>,
    lfofreqtospeed: [i64; 256],
    overshoot: Vec<i32>,
}

const ATTACK_SHAPE: [f64; 21] = [
    0.000, 0.000, 0.005, 0.058, 0.116, 0.203, 0.280, 0.326, 0.372, 0.433, 0.493, 0.537, 0.580,
    0.621, 0.662, 0.703, 0.744, 0.807, 0.899, 0.947, 1.000,
];
const OVERSHOOT: [f64; 9] = [0.075, 0.081, 0.067, 0.053, 0.040, 0.029, 0.018, 0.007, 0.0];
const FILTER_ATTEN: [i32; 16] = [
    65536, 61869, 57079, 53269, 49145, 44820, 40877, 37690, 32845, 30653, 28607, 26392, 24630,
    22463, 20487, 18470,
];

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let mut freqtable = vec![0i64; 65536];
        for c in 0..65536usize {
            let v = ((c as f64 - 0xE000 as f64) / 4096.0).exp2() * 65536.0 * 65536.0;
            freqtable[c] = v as u64 as i64;
        }
        freqtable[0] = 0;
        let mut attentable = [0i32; 256];
        let mut out = 65535.0f64;
        let step = 1.09018f64.sqrt();
        for a in attentable.iter_mut() {
            *a = d2i(out);
            out /= step;
        }
        attentable[255] = 0;
        let mut db_to_vol = vec![0i32; 65537];
        out = 65535.0;
        for c in 0..0x10000 {
            db_to_vol[c] = d2i(out);
            out /= 1.00016923970;
        }
        db_to_vol[0xFFFF] = 0;
        db_to_vol[0x10000] = 0;
        let mut amp_to_db = vec![0i32; 65537];
        for c in 1..0x10000usize {
            amp_to_db[c] = d2i(-680.32142884264 * 20.0 * (c as f64 / 65535.0).log10());
        }
        amp_to_db[0] = 65535;
        amp_to_db[0x10000] = 0;
        // 7-bit "float" divisor of the Creative driver tables
        let divisor = |c: i32| -> i32 {
            let idx = c - 1;
            let group = (idx >> 4) & 7;
            let m = idx & 15;
            if group == 0 { m + 1 } else { (m + 17) << (group - 1) }
        };
        let mut attack_to_samples = [0i32; 128];
        for c in 0..128 {
            let millis: f32 = if c == 0 { 0.0 } else { (11878.0f64 / divisor(c) as f64) as f32 };
            attack_to_samples[c as usize] = d2i(44.1 * millis as f64);
        }
        let mut decay = [0i32; 128];
        for c in 1..128 {
            let db_per_s = 100.0 / (47.513 / divisor(c) as f64);
            decay[c as usize] =
                d2i(db_per_s / 44100.0 * ((1i32 << 21) as f64 / 96.0) * 65536.0 + 0.5);
        }
        let mut lfotable = vec![0i32; 65536];
        for c in 0..65536i32 {
            let d = (c + 16384) & 65535;
            lfotable[c as usize] =
                if d >= 32768 { 32768 + ((32768 - d) * 2) } else { (d * 2) - 32768 };
        }
        let mut lfofreqtospeed = [0i64; 256];
        out = 0.01;
        for s in lfofreqtospeed.iter_mut() {
            *s = (out * 65536.0 / 44100.0 * 65536.0 * 65536.0) as u64 as i64;
            out += 0.042;
        }
        let mut overshoot = vec![0i32; (8 * OVERSHOOT_STEP) as usize];
        for (s, o) in overshoot.iter_mut().enumerate() {
            let s = s as i32;
            let i = (s / OVERSHOOT_STEP) as usize;
            let f = (s % OVERSHOOT_STEP) as f64 / OVERSHOOT_STEP as f64;
            *o = d2i(4096.0 * (1.0 + OVERSHOOT[i] + (OVERSHOOT[i + 1] - OVERSHOOT[i]) * f));
        }
        Tables {
            freqtable,
            attentable,
            db_to_vol,
            amp_to_db,
            attack_to_samples,
            decay,
            lfotable,
            lfofreqtospeed,
            overshoot,
        }
    })
}

#[inline]
fn overshoot_q12(t: &Tables, samples: i32) -> i32 {
    if samples < 0 || samples >= 8 * OVERSHOOT_STEP { 4096 } else { t.overshoot[samples as usize] }
}

#[inline]
fn attack_amp_index(phase: i32) -> usize {
    let mut pos = phase as f64 / (1i32 << 21) as f64 * 20.0;
    if pos < 0.0 { pos = 0.0; }
    if pos > 20.0 { pos = 20.0; }
    let mut idx = pos as i32;
    if idx > 19 { idx = 19; }
    let i = idx as usize;
    let amp = ATTACK_SHAPE[i] + (ATTACK_SHAPE[i + 1] - ATTACK_SHAPE[i]) * (pos - idx as f64);
    d2i(amp * 65536.0) as usize
}

fn mod_attack_calc(phase: i32) -> i32 {
    let mut x = phase as f64 / (1i32 << 21) as f64;
    if x < 0.0 { x = 0.0; }
    if x > 1.0 { x = 1.0; }
    d2i((1.0 - (1.0 - x).powf(13.5)) * (1i32 << 21) as f64)
}

// ---------------------------------------------------------------------------
// Chamberlin filter, EQ and reverb constants
// ---------------------------------------------------------------------------
const CHAM_BASE_HZ: f64 = 101.81;
const CHAM_CENTS: f64 = 29.3843;
const CHAM_Q0: f64 = 0.931;
const CHAM_DB_PER_Q: f64 = 1.5;
const CHAM_TOP_LO_HZ: f64 = 2653.0;
const CHAM_TOP_HI_HZ: f64 = 6870.0;
const CHAM_TOP_DB: [f64; 16] =
    [0.0, 0.5, 1.25, 1.75, 2.5, 3.25, 4.25, 5.0, 6.25, 7.25, 9.0, 10.75, 12.5, 13.75, 15.25, 16.75];

/// log2(6870/2653): GCC folds it at compile time (correctly rounded); this is
/// the same double, so the run-time libm cannot introduce a 1-ulp difference.
fn cham_top_log() -> f64 {
    static V: OnceLock<f64> = OnceLock::new();
    *V.get_or_init(|| (CHAM_TOP_HI_HZ / CHAM_TOP_LO_HZ).log2())
}

#[inline]
fn cham_q_db(q: i32, fc: f64) -> f64 {
    let mut t = (fc / CHAM_TOP_LO_HZ).log2() / cham_top_log();
    if t < 0.0 { t = 0.0; }
    if t > 1.0 { t = 1.0; }
    (1.0 - t) * q as f64 * CHAM_DB_PER_Q + t * CHAM_TOP_DB[q as usize]
}

const EQ_TREBLE: [(f64, f64); 12] = [
    (-11.9, 1811.0), (-8.5, 1542.0), (-5.9, 1313.0), (-4.1, 1211.0), (-1.2, 1031.0), (0.0, 1000.0),
    (1.9, 1261.0), (3.5, 1671.0), (5.97, 2231.0), (7.90, 2457.0), (9.69, 2188.0), (11.16, 2231.0),
];
const EQ_BASS: [(f64, f64); 12] = [
    (-11.9, 224.0), (-8.4, 273.0), (-5.9, 321.0), (-4.0, 362.0), (-1.1, 426.0), (0.0, 100.0),
    (2.0, 500.0), (3.5, 564.0), (6.0, 636.0), (8.0, 718.0), (9.6, 778.0), (12.0, 914.0),
];
const EQ_BASS_PARM: [[u16; 2]; 12] = [
    [0xD26A, 0xD36A], [0xD25B, 0xD35B], [0xD24C, 0xD34C], [0xD23D, 0xD33D], [0xD21F, 0xD31F],
    [0xC208, 0xC308], [0xC219, 0xC319], [0xC22A, 0xC32A], [0xC24C, 0xC34C], [0xC26E, 0xC36E],
    [0xC248, 0xC384], [0xC26A, 0xC36A],
];
const EQ_TREBLE_PARM: [[u16; 8]; 12] = [
    [0x821E, 0xC26A, 0x031E, 0xC36A, 0x021E, 0xD208, 0x831E, 0xD308],
    [0x821E, 0xC25B, 0x031E, 0xC35B, 0x021E, 0xD208, 0x831E, 0xD308],
    [0x821E, 0xC24C, 0x031E, 0xC34C, 0x021E, 0xD208, 0x831E, 0xD308],
    [0x821E, 0xC23D, 0x031E, 0xC33D, 0x021E, 0xD208, 0x831E, 0xD308],
    [0x821E, 0xC21F, 0x031E, 0xC31F, 0x021E, 0xD208, 0x831E, 0xD308],
    [0x821E, 0xD208, 0x031E, 0xD308, 0x021E, 0xD208, 0x831E, 0xD308],
    [0x821E, 0xD208, 0x031E, 0xD308, 0x021D, 0xD219, 0x831D, 0xD319],
    [0x821E, 0xD208, 0x031E, 0xD308, 0x021C, 0xD22A, 0x831C, 0xD32A],
    [0x821E, 0xD208, 0x031E, 0xD308, 0x021A, 0xD24C, 0x831A, 0xD34C],
    [0x821E, 0xD208, 0x031E, 0xD308, 0x0219, 0xD26E, 0x8319, 0xD36E],
    [0x821D, 0xD219, 0x031D, 0xD319, 0x0219, 0xD26E, 0x8319, 0xD36E],
    [0x821C, 0xD22A, 0x031C, 0xD32A, 0x0219, 0xD26E, 0x8319, 0xD36E],
];

#[inline]
fn eq_word_match(reg: u16, table: u16) -> bool {
    let swapped = (reg & 0xFF00) | ((reg & 0x0F) << 4) | ((reg & 0xF0) >> 4);
    reg == table || swapped == table
}

fn eq_design(q: &mut [f64; 5], s: (f64, f64), high: bool) {
    let a = 10.0f64.powf(s.0 / 40.0);
    let w0 = 2.0 * std::f64::consts::PI * s.1 / 44100.0;
    let cw = w0.cos();
    let alpha = w0.sin() / 2.0 * ((a + 1.0 / a) * (1.0 / 0.5 - 1.0) + 2.0).sqrt();
    let sq = 2.0 * a.sqrt() * alpha;
    let (b0, b1, b2, a0, a1, a2);
    if high {
        b0 = a * ((a + 1.0) + (a - 1.0) * cw + sq);
        b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cw);
        b2 = a * ((a + 1.0) + (a - 1.0) * cw - sq);
        a0 = (a + 1.0) - (a - 1.0) * cw + sq;
        a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cw);
        a2 = (a + 1.0) - (a - 1.0) * cw - sq;
    } else {
        b0 = a * ((a + 1.0) - (a - 1.0) * cw + sq);
        b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cw);
        b2 = a * ((a + 1.0) - (a - 1.0) * cw - sq);
        a0 = (a + 1.0) + (a - 1.0) * cw + sq;
        a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cw);
        a2 = (a + 1.0) + (a - 1.0) * cw - sq;
    }
    *q = [b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0];
}

const RV_SLOTS: [[u8; 2]; 28] = [
    [1, 0x03], [1, 0x05], [4, 0x1F], [1, 0x07], [2, 0x14], [2, 0x16], [1, 0x0F], [1, 0x17],
    [1, 0x1F], [2, 0x07], [2, 0x0F], [2, 0x17], [2, 0x1D], [2, 0x1F], [3, 0x01], [3, 0x03],
    [1, 0x09], [1, 0x0B], [1, 0x11], [1, 0x13], [1, 0x19], [1, 0x1B], [2, 0x01], [2, 0x03],
    [2, 0x09], [2, 0x0B], [2, 0x11], [2, 0x13],
];
const RV_PARM: [[u16; 28]; 8] = [
    [0xB488, 0xA450, 0x9550, 0x84B5, 0x383A, 0x3EB5, 0x72F4, 0x72A4, 0x7254, 0x7204, 0x7204, 0x7204, 0x4416, 0x4516,
     0xA490, 0xA590, 0x842A, 0x852A, 0x842A, 0x852A, 0x8429, 0x8529, 0x8429, 0x8529, 0x8428, 0x8528, 0x8428, 0x8528],
    [0xB488, 0xA458, 0x9558, 0x84B5, 0x383A, 0x3EB5, 0x7284, 0x7254, 0x7224, 0x7224, 0x7254, 0x7284, 0x4448, 0x4548,
     0xA440, 0xA540, 0x842A, 0x852A, 0x842A, 0x852A, 0x8429, 0x8529, 0x8429, 0x8529, 0x8428, 0x8528, 0x8428, 0x8528],
    [0xB488, 0xA460, 0x9560, 0x84B5, 0x383A, 0x3EB5, 0x7284, 0x7254, 0x7224, 0x7224, 0x7254, 0x7284, 0x4416, 0x4516,
     0xA490, 0xA590, 0x842C, 0x852C, 0x842C, 0x852C, 0x842B, 0x852B, 0x842B, 0x852B, 0x842A, 0x852A, 0x842A, 0x852A],
    [0xB488, 0xA470, 0x9570, 0x84B5, 0x383A, 0x3EB5, 0x7284, 0x7254, 0x7224, 0x7224, 0x7254, 0x7284, 0x4448, 0x4548,
     0xA440, 0xA540, 0x842B, 0x852B, 0x842B, 0x852B, 0x842A, 0x852A, 0x842A, 0x852A, 0x8429, 0x8529, 0x8429, 0x8529],
    [0xB488, 0xA470, 0x9570, 0x84B5, 0x383A, 0x3EB5, 0x7254, 0x7234, 0x7224, 0x7254, 0x7264, 0x7294, 0x44C3, 0x45C3,
     0xA404, 0xA504, 0x842A, 0x852A, 0x842A, 0x852A, 0x8429, 0x8529, 0x8429, 0x8529, 0x8428, 0x8528, 0x8428, 0x8528],
    [0xB4FF, 0xA470, 0x9570, 0x84B5, 0x383A, 0x3EB5, 0x7234, 0x7234, 0x7234, 0x7234, 0x7234, 0x7234, 0x4448, 0x4548,
     0xA440, 0xA540, 0x842A, 0x852A, 0x842A, 0x852A, 0x8429, 0x8529, 0x8429, 0x8529, 0x8428, 0x8528, 0x8428, 0x8528],
    [0xB4FF, 0xA470, 0x9500, 0x84B5, 0x333A, 0x39B5, 0x7204, 0x7204, 0x7204, 0x7204, 0x7204, 0x72F4, 0x4400, 0x4500,
     0xA4FF, 0xA5FF, 0x8420, 0x8520, 0x8420, 0x8520, 0x8420, 0x8520, 0x8420, 0x8520, 0x8420, 0x8520, 0x8420, 0x8520],
    [0xB4FF, 0xA490, 0x9590, 0x8474, 0x333A, 0x39B5, 0x7204, 0x7204, 0x7204, 0x7204, 0x7204, 0x72F4, 0x4400, 0x4500,
     0xA4FF, 0xA5FF, 0x8420, 0x8520, 0x8420, 0x8520, 0x8420, 0x8520, 0x8420, 0x8520, 0x8420, 0x8520, 0x8420, 0x8520],
];
const RV_ROOM: [[f32; 4]; 8] = [
    [0.613, 0.045, 0.0, 0.347], [0.583, 0.08, 0.0, 0.587], [0.647, 0.03, 0.0, 0.620],
    [0.692, 0.09, 0.0, 0.849], [0.672, 0.06, 0.0, 0.988], [0.694, 0.10, 0.0, 0.912],
    [0.0, 0.0, 200.0, 0.38], [0.7, 0.0, 150.0, 0.54],
];
const RV_ECHO_PRE_MS: f32 = 0.0;
struct EchoParm { per: i32, d: [i32; 2], fb: f32, c: [f32; 2], g: [f32; 2] }
const RV_ECHO_PARM: [EchoParm; 2] = [
    EchoParm { per: 5149, d: [5060, 4906], fb: 0.432, c: [1.0, 1.0], g: [0.945, 0.945] },
    EchoParm { per: 10408, d: [5094, 10187], fb: 0.313, c: [1.0, 1.0], g: [0.915, 0.496] },
];
const RV_ER_TAP: [[i32; 17]; 2] = [
    [57, 250, 327, 432, 596, 702, 778, 1030, 1135, 1388, 1493, 1570, 1646, 1927, 2003, 2197, 2273],
    [44, 220, 309, 397, 573, 662, 750, 1014, 1102, 1367, 1455, 1544, 1632, 1896, 1984, 2161, 2249],
];
const RV_ER_W: [f32; 17] = [
    0.4528, 0.3256, 0.3362, 0.1924, 0.1673, 0.4171, 0.1225, 0.2145, 0.3240, 0.1304, 0.1673, 0.1871,
    0.1265, 0.1897, 0.1049, 0.0949, 0.0837,
];
const RV_ER_GAIN: [f32; 8] = [0.639, 0.417, 0.409, 0.408, 0.324, 0.435, 0.0, 0.0];

// ---------------------------------------------------------------------------
// Voice state. 32-bit registers are kept whole; the C unions become accessors.
// ---------------------------------------------------------------------------
#[derive(Clone, Copy, Default)]
struct Env {
    state: i32,
    delay_samples: i32,
    hold_samples: i32,
    attack_samples: i32,
    value_amp_hz: i32,
    value_db_oct: i32,
    sustain_value_db_oct: i32,
    attack_amount_amp_hz: i32,
    ramp_amount_db_oct: i32,
    ramp_frac: i32,
}

impl Env {
    /// emu8k_ramp_step: Q16 decay/release step with carried fraction.
    #[inline]
    fn ramp_step(&mut self) -> i32 {
        let s = self.ramp_amount_db_oct as i64 + self.ramp_frac as i64;
        self.ramp_frac = (s & 0xFFFF) as i32;
        (s >> 16) as i32
    }
}

#[derive(Clone, Copy, Default)]
struct Voice {
    cpf: u32,
    ptrx: u32,
    cvcf: u32,
    slide_last: i32,
    vtft: u32,
    z2: u32,
    z1: u32,
    psst: u32,
    csl: u32,
    ccca: u32,
    envvol: u16,
    dcysusv: u16,
    envval: u16,
    dcysus: u16,
    atkhldv: u16,
    lfo1val: u16,
    lfo2val: u16,
    atkhld: u16,
    ip: u16,
    ifatn: u16,
    pefe: u16,
    fmmod: u16,
    tremfrq: u16,
    fm2frq2: u16,
    env_engine_on: bool,
    addr: u64,
    loop_start: u64,
    loop_end: u64,
    initial_att: i32,
    initial_filter: i32,
    vol_env: Env,
    mod_env: Env,
    lfo1_speed: i64,
    lfo2_speed: i64,
    lfo1_count: u64,
    lfo2_count: u64,
    lfo1_delay: i32,
    lfo2_delay: i32,
    vol_l: i32,
    vol_r: i32,
    fixed_modenv_filter_height: i16,
    fixed_modenv_pitch_height: i16,
    fixed_lfo1_filt_mod: i16,
    fixed_lfo1_vibrato: i16,
    fixed_lfo1_tremolo: i16,
    fixed_lfo2_vibrato: i16,
    filterq_idx: i32,
    filt_att: i32,
    cham_lp: f64,
    cham_bp: f64,
    overshoot_samples: i32,
    filt_oct_target: f64,
    filt_oct_curr: f64,
    cham_cache_ok: bool,
    cham_cache_q: i32,
    cham_cache_cutoff: i32,
    cham_cache_oct: f64,
    cham_cache_f: f64,
    cham_cache_qd: f64,
}

#[inline(always)] fn hi16(v: u32) -> u16 { (v >> 16) as u16 }
#[inline(always)] fn set_hi16(v: &mut u32, x: u16) { *v = (*v & 0xFFFF) | ((x as u32) << 16); }
#[inline(always)] fn set_lo16(v: &mut u32, x: u16) { *v = (*v & 0xFFFF_0000) | x as u32; }
#[inline(always)] fn int_addr(a: u64) -> u32 { (a >> 32) as u32 }
#[inline(always)] fn set_int_addr(a: &mut u64, v: u32) { *a = (*a & 0xFFFF_FFFF) | ((v as u64) << 32); }
#[inline(always)] fn fract_addr(a: u64) -> u16 { (a >> 16) as u16 }

/// WRITE16_SWITCH: lo/hi word by bit 1 of the port.
#[inline(always)]
fn write16(addr: u16, var: &mut u32, val: u16) {
    if addr & 2 == 0 { set_lo16(var, val) } else { set_hi16(var, val) }
}
#[inline(always)]
fn read16(addr: u16, var: u32) -> u16 {
    if addr & 2 == 0 { var as u16 } else { (var >> 16) as u16 }
}

impl Voice {
    #[inline] fn cpf_curr_pitch(&self) -> u16 { hi16(self.cpf) }
    #[inline] fn ptrx_revb_send(&self) -> u8 { (self.ptrx >> 8) as u8 }
    #[inline] fn ptrx_pit_target(&self) -> u16 { hi16(self.ptrx) }
    #[inline] fn set_ptrx_pit_target(&mut self, v: u16) { set_hi16(&mut self.ptrx, v) }
    #[inline] fn cvcf_curr_volume(&self) -> u16 { hi16(self.cvcf) }
    #[inline] fn vtft_vol_target(&self) -> u16 { hi16(self.vtft) }
    #[inline] fn vtft_filter_target(&self) -> u16 { self.vtft as u16 }
    #[inline] fn csl_chor_send(&self) -> u8 { (self.csl >> 24) as u8 }
    #[inline] fn ifatn_init_filter(&self) -> u8 { (self.ifatn >> 8) as u8 }
    #[inline] fn pefe_filter(&self) -> i8 { self.pefe as u8 as i8 }
    #[inline] fn fmmod_filt(&self) -> i8 { self.fmmod as u8 as i8 }
}

/// Signed 8-bit depth to the +-0x4000 fixed-point form (`x * 0x4000 / div`).
#[inline]
fn fixed_depth(x: i8) -> i16 {
    let divider: i32 = if x < 0 { 0x80 } else { 0x7F };
    ((x as i32) * 0x4000 / divider) as i16
}

#[derive(Clone, Copy, PartialEq)]
enum Page { Rom(usize), Ram(usize), Empty }

/// The emulated EMU8000 (86Box `emu8k_t`).
pub struct Emu8k {
    voice: Box<[Voice; 32]>,
    hwcf1: u16, hwcf2: u16, hwcf3: u16,
    hwcf4: u32, hwcf5: u32, hwcf6: u32, hwcf7: u32,
    init1: [u16; 32], init2: [u16; 32], init3: [u16; 32], init4: [u16; 32],
    smalr: u32, smarr: u32, smalw: u32, smarw: u32,
    smld_buffer: u16, smrd_buffer: u16,
    wc: u16,
    id: u16,
    eq_bass: i32, eq_treble: i32,
    eq_coef: [[f64; 5]; 2],
    eq_z: [[[f64; 2]; 2]; 2],
    // fitted reverb
    rv_comb: Vec<f32>, // [2][8][1664]
    rv_comb_len: [[i32; 8]; 2],
    rv_comb_pos: [[i32; 8]; 2],
    rv_comb_store: [[f32; 8]; 2],
    rv_ap: Vec<f32>, // [2][4][600]
    rv_ap_len: [[i32; 4]; 2],
    rv_ap_pos: [[i32; 4]; 2],
    rv_pre: Vec<f32>, // 13231
    rv_pre_len: i32,
    rv_pre_pos: i32,
    rv_preset: i32,
    rv_feedback: f32,
    rv_damp: f32,
    rv_in_gain: f32,
    rv_out_gain: f32,
    rv_echo_mode: i32,
    rv_echo_x: Vec<f32>,
    rv_echo_z: Vec<f32>,
    rv_echo_pos: i32,
    rv_echo_per: i32,
    rv_echo_d: [i32; 2],
    rv_echo_fb: f32,
    rv_echo_c: [f32; 2],
    rv_echo_g: [f32; 2],
    rv_er: Vec<f32>, // 2400
    rv_er_pos: i32,
    rv_er_gain: f32,
    // memory
    rom: Vec<i16>,
    ram: Vec<i16>,
    pages: [Page; 256],
    ram_end_addr: u32,
    cur_reg: i32,
    cur_voice: usize,
    // chorus
    cho_write: i32,
    cho_feedback: i32,
    cho_delay_central: i32,
    cho_lfodepth: f64,
    cho_delay_right: f64,
    cho_lfo_inc: u64,
    cho_lfo_pos: u64,
    cho_line: Vec<i32>, // EMU8K_LFOCHORUS_SIZE
    chorus_in: Vec<i32>,
    reverb_in: Vec<i32>,
    pub pos: usize,
    pub buffer: Vec<i32>, // WTBUFLEN*2
    /// wavetable_pos_global of the C harness: the frame to render up to.
    pub wt_pos: usize,
    random_helper: i32,
    dmareadbit: u32,
    dmawritebit: u32,
    mod_attack_cache: Vec<i32>,
}

const COMB_N: usize = 1664;
const AP_N: usize = 600;

impl Emu8k {
    /// emu8k_init. `rom` is the 1 MB wave ROM image as words (may be shorter
    /// by one word, or empty = silence); `onboard_ram` in KB.
    pub fn new(rom_words: &[i16], onboard_ram: i32) -> Self {
        let _ = tables();
        let mut rom = vec![0i16; 0x80000];
        let n = rom_words.len().min(0x80000);
        rom[..n].copy_from_slice(&rom_words[..n]);
        // AWE-DUMP images are offset by one word
        if rom[3] as u16 == 0x314d && rom[4] as u16 == 0x474d {
            rom.copy_within(1.., 0);
            rom[0x7ffff] = 0;
        }
        let mut pages = [Page::Empty; 256];
        let mut j = 0usize;
        while j < 8 { pages[j] = Page::Rom(j * 0x10000); j += 1; }
        while j < 0x20 { pages[j] = Page::Empty; j += 1; }
        let mut ram = Vec::new();
        let ram_end_addr;
        if onboard_ram > 0 {
            let kb = onboard_ram.min(0x7000);
            ram = vec![0i16; kb as usize * 512];
            for i in 0..(kb >> 7) as usize {
                if j < 256 { pages[j] = Page::Ram(i * 0x10000); }
                j += 1;
            }
            ram_end_addr = RAM_START + ((kb as u32) << 9);
        } else {
            ram_end_addr = RAM_START;
        }
        let mut e = Emu8k {
            voice: Box::new([Voice::default(); 32]),
            hwcf1: 0x59, hwcf2: 0x20, hwcf3: 0,
            hwcf4: 0, hwcf5: 0, hwcf6: 0, hwcf7: 0,
            init1: [0; 32], init2: [0; 32], init3: [0; 32], init4: [0; 32],
            smalr: 0, smarr: 0, smalw: 0, smarw: 0, smld_buffer: 0, smrd_buffer: 0,
            wc: 0, id: 0,
            eq_bass: -1, eq_treble: -1,
            eq_coef: [[0.0; 5]; 2],
            eq_z: [[[0.0; 2]; 2]; 2],
            rv_comb: vec![0.0; 2 * 8 * COMB_N],
            rv_comb_len: [[0; 8]; 2], rv_comb_pos: [[0; 8]; 2], rv_comb_store: [[0.0; 8]; 2],
            rv_ap: vec![0.0; 2 * 4 * AP_N],
            rv_ap_len: [[0; 4]; 2], rv_ap_pos: [[0; 4]; 2],
            rv_pre: vec![0.0; 13231], rv_pre_len: 0, rv_pre_pos: 0, rv_preset: 0,
            rv_feedback: 0.0, rv_damp: 0.0, rv_in_gain: 0.0, rv_out_gain: 0.0,
            rv_echo_mode: 0, rv_echo_x: vec![0.0; 16384], rv_echo_z: vec![0.0; 16384],
            rv_echo_pos: 0, rv_echo_per: 0, rv_echo_d: [0; 2], rv_echo_fb: 0.0,
            rv_echo_c: [0.0; 2], rv_echo_g: [0.0; 2],
            rv_er: vec![0.0; 2400], rv_er_pos: 0, rv_er_gain: 0.0,
            rom, ram, pages, ram_end_addr,
            cur_reg: 0, cur_voice: 0,
            cho_write: 0, cho_feedback: 0, cho_delay_central: 0, cho_lfodepth: 0.0,
            cho_delay_right: 0.0, cho_lfo_inc: 0, cho_lfo_pos: 0,
            cho_line: vec![0; LFOCHORUS_SIZE as usize],
            chorus_in: vec![0; WTBUFLEN], reverb_in: vec![0; WTBUFLEN],
            pos: 0, buffer: vec![0; WTBUFLEN * 2], wt_pos: 0,
            random_helper: 0, dmareadbit: 0, dmawritebit: 0,
            mod_attack_cache: Vec::new(),
        };
        e.rv_init();
        e
    }

    pub fn ram_mut(&mut self) -> &mut [i16] { &mut self.ram }

    #[inline(always)]
    fn read_mem(&self, a: u32) -> i16 {
        let hb = ((a >> 16) & 0xFF) as usize;
        let lw = (a & 0xFFFF) as usize;
        match self.pages[hb] {
            Page::Rom(o) => self.rom[o + lw],
            Page::Ram(o) => self.ram[o + lw],
            Page::Empty => 0,
        }
    }

    fn write_mem(&mut self, addr: u32, val: u16) {
        let mut addr = addr & MEM_MASK;
        if self.ram.is_empty() || addr < RAM_START || addr >= FM_ADDR { return; }
        // wraps like the card (memory size detection of some programs)
        while addr >= self.ram_end_addr { addr -= self.ram_end_addr - RAM_START; }
        let idx = (addr - RAM_START) as usize;
        if idx < self.ram.len() { self.ram[idx] = val as i16; }
    }

    /// EMU8K_READ_INTERP_BSPLINE4 (single-precision, as in C).
    #[inline(always)]
    fn interp_bspline4(&self, a: u32, fract: u16) -> i32 {
        let g = fract as f32 / 65536.0f32;
        let g2 = g * g;
        let g3 = g2 * g;
        let u = 1.0f32 - g;
        let p0 = self.read_mem(a) as f32;
        let p1 = self.read_mem(a.wrapping_add(1)) as f32;
        let p2 = self.read_mem(a.wrapping_add(2)) as f32;
        let p3 = self.read_mem(a.wrapping_add(3)) as f32;
        f2i((u * u * u * p0 + (3.0f32 * g3 - 6.0f32 * g2 + 4.0f32) * p1
            + (-3.0f32 * g3 + 3.0f32 * g2 + 3.0f32 * g + 1.0f32) * p2
            + g3 * p3)
            / 6.0f32)
    }

    fn mod_attack_value(&mut self, phase: i32) -> i32 {
        let index = phase.clamp(0, 1 << 21) as usize;
        if self.mod_attack_cache.is_empty() {
            self.mod_attack_cache = vec![0; (1 << 21) + 1];
        }
        if self.mod_attack_cache[index] == 0 {
            self.mod_attack_cache[index] = mod_attack_calc(index as i32) + 1;
        }
        self.mod_attack_cache[index] - 1
    }

    // ------------------------------------------------------------------ reverb
    fn rv_set_preset(&mut self, preset: i32) {
        let r = RV_ROOM[preset as usize];
        self.rv_preset = preset;
        self.rv_er_gain = RV_ER_GAIN[preset as usize];
        self.rv_echo_mode = if preset == 6 { 1 } else if preset == 7 { 2 } else { 0 };
        if self.rv_echo_mode != 0 {
            let e = &RV_ECHO_PARM[(preset - 6) as usize];
            self.rv_echo_per = e.per;
            self.rv_echo_fb = e.fb;
            self.rv_echo_d = e.d;
            self.rv_echo_c = e.c;
            self.rv_echo_g = e.g;
            self.rv_echo_pos = 0;
            self.rv_echo_x.fill(0.0);
            self.rv_echo_z.fill(0.0);
        }
        self.rv_feedback = 0.7f32 + r[0] * 0.28f32;
        self.rv_damp = r[1];
        self.rv_in_gain = 1.0f32 - self.rv_feedback;
        self.rv_out_gain = r[3];
        let pre = if self.rv_echo_mode != 0 { RV_ECHO_PRE_MS } else { r[2] };
        let len = f2i(pre * 44100.0f32 / 1000.0f32);
        if len != self.rv_pre_len {
            self.rv_pre_len = len;
            self.rv_pre_pos = 0;
            self.rv_pre.fill(0.0);
        }
    }

    fn rv_init(&mut self) {
        const COMB: [i32; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
        const AP: [i32; 4] = [556, 441, 341, 225];
        for ch in 0..2 {
            let spread = if ch == 1 { 23 } else { 0 };
            for i in 0..8 { self.rv_comb_len[ch][i] = COMB[i] + spread; }
            for i in 0..4 { self.rv_ap_len[ch][i] = AP[i] + spread; }
        }
        self.rv_pre_len = -1;
        self.rv_set_preset(4); // hall 2, the driver default
    }

    fn rv_decode(&mut self) {
        let (mut best, mut best_hits) = (-1i32, 0);
        for p in 0..8 {
            let mut hits = 0;
            for i in 0..28 {
                let slot = RV_SLOTS[i][1] as usize;
                let v = match RV_SLOTS[i][0] {
                    1 => self.init1[slot],
                    2 => self.init2[slot],
                    3 => self.init3[slot],
                    _ => self.init4[slot],
                };
                hits += (v == RV_PARM[p][i]) as i32;
            }
            if hits > best_hits { best_hits = hits; best = p as i32; }
        }
        if best_hits >= 24 && best != self.rv_preset { self.rv_set_preset(best); }
    }

    fn work_reverb_fitted(&mut self, start: usize, count: usize) {
        self.rv_decode();
        for n in 0..count {
            let out_idx = (start + n) * 2;
            let mut inp = self.reverb_in[start + n] as f32 / 32768.0f32;
            if self.rv_pre_len > 0 {
                let p = self.rv_pre_pos as usize;
                let delayed = self.rv_pre[p];
                self.rv_pre[p] = inp;
                self.rv_pre_pos += 1;
                if self.rv_pre_pos >= self.rv_pre_len { self.rv_pre_pos = 0; }
                inp = delayed;
            }
            if self.rv_echo_mode != 0 {
                let pos = self.rv_echo_pos;
                let old = ((pos - self.rv_echo_per) & 16383) as usize;
                self.rv_echo_z[pos as usize] = self.rv_echo_fb * (self.rv_echo_x[old] + self.rv_echo_z[old]);
                self.rv_echo_x[pos as usize] = inp;
                for ch in 0..2 {
                    let p = ((pos - self.rv_echo_d[ch]) & 16383) as usize;
                    let v = self.rv_echo_c[ch] * self.rv_echo_x[p] + self.rv_echo_z[p];
                    let add = f2i(v * self.rv_echo_g[ch] * 32768.0f32);
                    self.buffer[out_idx + ch] = self.buffer[out_idx + ch].wrapping_add(add);
                }
                self.rv_echo_pos = (pos + 1) & 16383;
                continue;
            }
            let scaled = inp * self.rv_in_gain;
            let mut er = [0.0f32; 2];
            if self.rv_er_gain > 0.0 {
                self.rv_er[self.rv_er_pos as usize] = inp;
                for ch in 0..2 {
                    let mut sum = 0.0f32;
                    for t in 0..17 {
                        let mut p = self.rv_er_pos - RV_ER_TAP[ch][t];
                        if p < 0 { p += 2400; }
                        sum += self.rv_er[p as usize] * RV_ER_W[t];
                    }
                    er[ch] = sum * self.rv_er_gain;
                }
                self.rv_er_pos += 1;
                if self.rv_er_pos >= 2400 { self.rv_er_pos = 0; }
            }
            for ch in 0..2 {
                let mut acc = 0.0f32;
                for i in 0..8 {
                    let base = (ch * 8 + i) * COMB_N;
                    let pos = self.rv_comb_pos[ch][i];
                    let out = self.rv_comb[base + pos as usize];
                    let st = out * (1.0f32 - self.rv_damp) + self.rv_comb_store[ch][i] * self.rv_damp;
                    self.rv_comb_store[ch][i] = st;
                    self.rv_comb[base + pos as usize] = scaled + st * self.rv_feedback;
                    let mut next = pos + 1;
                    if next >= self.rv_comb_len[ch][i] { next %= self.rv_comb_len[ch][i]; }
                    self.rv_comb_pos[ch][i] = next;
                    acc += out;
                }
                acc *= 0.125f32;
                for i in 0..4 {
                    let base = (ch * 4 + i) * AP_N;
                    let pos = self.rv_ap_pos[ch][i];
                    let buf = self.rv_ap[base + pos as usize];
                    self.rv_ap[base + pos as usize] = acc + buf * 0.5f32;
                    let mut next = pos + 1;
                    if next >= self.rv_ap_len[ch][i] { next %= self.rv_ap_len[ch][i]; }
                    self.rv_ap_pos[ch][i] = next;
                    acc = buf - acc;
                }
                let add = f2i((acc * self.rv_out_gain + er[ch]) * 32768.0f32);
                self.buffer[out_idx + ch] = self.buffer[out_idx + ch].wrapping_add(add);
            }
        }
    }

    // ------------------------------------------------------------------ chorus
    #[inline]
    fn chorus_tap(line: &[i32], write: i32, delay: f64) -> i32 {
        let readdouble = write as f64 - delay;
        let mut read = d2i(readdouble);
        if read as f64 > readdouble { read -= 1; }
        let fraction_part = d2i((readdouble - read as f64) * 65536.0);
        read %= LFOCHORUS_SIZE;
        if read < 0 { read += LFOCHORUS_SIZE; }
        let next = (read + 1) % LFOCHORUS_SIZE;
        let a = line[read as usize];
        let b = line[next as usize];
        a.wrapping_add(b.wrapping_sub(a).wrapping_mul(fraction_part) >> 16)
    }

    fn work_chorus(&mut self, start: usize, count: usize) {
        for n in 0..count {
            let ia = int_addr(self.cho_lfo_pos);
            let phase = ((ia & 0xFFFF) as f64 + fract_addr(self.cho_lfo_pos) as f64 / 65536.0) / 65536.0;
            let tri = if phase < 0.5 { 4.0 * phase - 1.0 } else { 3.0 - 4.0 * phase };
            let offset_lfo = tri * self.cho_lfodepth;
            let delay_l = self.cho_delay_central as f64 + offset_lfo;
            let delay_r = delay_l - self.cho_delay_right;
            let dat_l = Self::chorus_tap(&self.cho_line, self.cho_write, delay_l);
            let dat_r = Self::chorus_tap(&self.cho_line, self.cho_write, delay_r);
            self.cho_line[self.cho_write as usize] =
                self.chorus_in[start + n].wrapping_add(dat_l.wrapping_mul(self.cho_feedback) >> 8);
            self.cho_write = (self.cho_write + 1) % LFOCHORUS_SIZE;
            self.cho_lfo_pos = self.cho_lfo_pos.wrapping_add(self.cho_lfo_inc);
            self.cho_lfo_pos &= 0x0000_FFFF_FFFF_FFFF; // int_address &= 0xFFFF
            let o = (start + n) * 2;
            self.buffer[o] = self.buffer[o].wrapping_add(dat_l);
            self.buffer[o + 1] = self.buffer[o + 1].wrapping_add(dat_r);
        }
    }

    // ---------------------------------------------------------------------- EQ
    fn work_eq(&mut self, start: usize, count: usize) {
        let v = [
            self.init4[0x01], self.init4[0x11], self.init3[0x11], self.init3[0x13], self.init3[0x1B],
            self.init4[0x07], self.init4[0x0B], self.init4[0x0D], self.init4[0x17], self.init4[0x19],
        ];
        let mut bass = if self.eq_bass < 0 { 5 } else { self.eq_bass };
        let mut treble = if self.eq_treble < 0 { 9 } else { self.eq_treble };
        for i in 0..12 {
            if eq_word_match(v[0], EQ_BASS_PARM[i][0]) && eq_word_match(v[1], EQ_BASS_PARM[i][1]) {
                bass = i as i32;
                break;
            }
        }
        for i in 0..12 {
            if (0..8).all(|k| eq_word_match(v[2 + k], EQ_TREBLE_PARM[i][k])) {
                treble = i as i32;
                break;
            }
        }
        if bass != self.eq_bass || treble != self.eq_treble {
            self.eq_bass = bass;
            self.eq_treble = treble;
            eq_design(&mut self.eq_coef[0], EQ_BASS[bass as usize], false);
            eq_design(&mut self.eq_coef[1], EQ_TREBLE[treble as usize], true);
        }
        for i in start * 2..(start + count) * 2 {
            let ch = i & 1;
            let mut x = self.buffer[i] as f64;
            for s in 0..2 {
                let q = &self.eq_coef[s];
                let z = &mut self.eq_z[s][ch];
                let y = q[0] * x + z[0];
                z[0] = q[1] * x - q[3] * y + z[1];
                z[1] = q[2] * x - q[4] * y;
                x = y;
            }
            self.buffer[i] = lrint32(x);
        }
    }

    // ------------------------------------------------------------------ render
    /// emu8k_update: render from `pos` up to `wt_pos`.
    pub fn update(&mut self) {
        if self.pos >= self.wt_pos { return; }
        let start = self.pos;
        let end = self.wt_pos.min(WTBUFLEN);
        if start >= end { return; }
        let num = end - start;
        let t = tables();
        let hwcf3 = self.hwcf3;
        for c in 0..32 {
            let mut v = self.voice[c];
            for pos in start..end {
                if v.cvcf_curr_volume() != 0 {
                    let mut dat = self.interp_bspline4(int_addr(v.addr), fract_addr(v.addr));
                    // Chamberlin SVF, bypassed only at Q0 / cutoff 0xFF / no downward mod
                    if v.filterq_idx != 0 || v.ifatn_init_filter() != 0xFF || v.filt_oct_curr < 0.0 {
                        if !v.cham_cache_ok
                            || v.cham_cache_q != v.filterq_idx
                            || v.cham_cache_cutoff != v.ifatn_init_filter() as i32
                            || v.cham_cache_oct != v.filt_oct_curr
                        {
                            let mut fc = CHAM_BASE_HZ
                                * 2.0f64.powf(v.ifatn_init_filter() as f64 * CHAM_CENTS / 1200.0 + v.filt_oct_curr);
                            if fc < CHAM_BASE_HZ { fc = CHAM_BASE_HZ; }
                            if fc > 44100.0 / 6.0 { fc = 44100.0 / 6.0; }
                            v.cham_cache_f = 2.0 * (std::f64::consts::PI * fc / 44100.0).sin();
                            v.cham_cache_qd = 1.0 / (CHAM_Q0 * 10.0f64.powf(cham_q_db(v.filterq_idx, fc) / 20.0));
                            v.cham_cache_q = v.filterq_idx;
                            v.cham_cache_cutoff = v.ifatn_init_filter() as i32;
                            v.cham_cache_oct = v.filt_oct_curr;
                            v.cham_cache_ok = true;
                        }
                        let f = v.cham_cache_f;
                        let qd = v.cham_cache_qd;
                        let inp = dat as f64 * v.filt_att as f64 / 65536.0;
                        v.cham_lp += f * v.cham_bp;
                        let hp = inp - v.cham_lp - qd * v.cham_bp;
                        v.cham_bp += f * hp;
                        let out = v.cham_lp.clamp(-32768.0, 32767.0);
                        dat = d2i(out);
                    }
                    if (hwcf3 & 0x04) != 0 && (v.ccca & 0x0400_0000) == 0 {
                        dat = dat.wrapping_mul(v.cvcf_curr_volume() as i32) >> 16;
                        if v.overshoot_samples >= 0 {
                            dat = ((dat as i64 * overshoot_q12(t, v.overshoot_samples) as i64) >> 12) as i32;
                            v.overshoot_samples += 1;
                            if v.overshoot_samples >= 8 * OVERSHOOT_STEP { v.overshoot_samples = -1; }
                        }
                        let b = pos * 2;
                        self.buffer[b] = self.buffer[b].wrapping_add(dat.wrapping_mul(v.vol_l) >> 8);
                        self.buffer[b + 1] = self.buffer[b + 1].wrapping_add(dat.wrapping_mul(v.vol_r) >> 8);
                        let rs = v.ptrx_revb_send() as i32;
                        if rs > 0 { self.reverb_in[pos] = self.reverb_in[pos].wrapping_add(dat.wrapping_mul(rs) >> 8); }
                        let cs = v.csl_chor_send() as i32;
                        if cs > 0 { self.chorus_in[pos] = self.chorus_in[pos].wrapping_add(dat.wrapping_mul(cs) >> 8); }
                    }
                }
                if v.env_engine_on {
                    let mut attenuation = v.initial_att;
                    let mut filtercut = v.initial_filter;
                    let mut currentpitch = v.ip as i32;
                    // volume envelope
                    {
                        let ve = &mut v.vol_env;
                        match ve.state {
                            ENV_DELAY => {
                                ve.delay_samples -= 1;
                                if ve.delay_samples <= 0 { ve.state = ENV_ATTACK; ve.delay_samples = 0; }
                                attenuation = 0x1FFFFF;
                            }
                            ENV_ATTACK => {
                                ve.value_amp_hz = ve.value_amp_hz.wrapping_add(ve.attack_amount_amp_hz);
                                if ve.value_amp_hz >= (1 << 21) {
                                    ve.value_amp_hz = 1 << 21;
                                    v.overshoot_samples = 0;
                                    ve.value_db_oct = 0;
                                    ve.state = if ve.hold_samples != 0 { ENV_HOLD } else { ENV_RAMP_UP };
                                }
                                attenuation = attenuation.wrapping_add(t.amp_to_db[attack_amp_index(ve.value_amp_hz)] << 5);
                            }
                            ENV_HOLD => {
                                ve.hold_samples -= 1;
                                if ve.hold_samples <= 0 { ve.state = ENV_RAMP_UP; }
                                attenuation = attenuation.wrapping_add(ve.value_db_oct);
                            }
                            ENV_RAMP_DOWN => {
                                let s = ve.ramp_step();
                                ve.value_db_oct = ve.value_db_oct.wrapping_sub(s);
                                if ve.value_db_oct <= ve.sustain_value_db_oct {
                                    ve.value_db_oct = ve.sustain_value_db_oct;
                                    ve.state = ENV_SUSTAIN;
                                }
                                attenuation = attenuation.wrapping_add(ve.value_db_oct);
                            }
                            ENV_RAMP_UP => {
                                let s = ve.ramp_step();
                                ve.value_db_oct = ve.value_db_oct.wrapping_add(s);
                                if ve.value_db_oct >= ve.sustain_value_db_oct {
                                    ve.value_db_oct = ve.sustain_value_db_oct;
                                    ve.state = ENV_SUSTAIN;
                                }
                                attenuation = attenuation.wrapping_add(ve.value_db_oct);
                            }
                            ENV_SUSTAIN => attenuation = attenuation.wrapping_add(ve.value_db_oct),
                            ENV_STOPPED => attenuation = 0x1FFFFF,
                            _ => {}
                        }
                    }
                    // modulation envelope
                    match v.mod_env.state {
                        ENV_DELAY => {
                            let me = &mut v.mod_env;
                            me.delay_samples -= 1;
                            if me.delay_samples <= 0 { me.state = ENV_ATTACK; me.delay_samples = 0; }
                        }
                        ENV_ATTACK => {
                            v.mod_env.value_amp_hz = v.mod_env.value_amp_hz.wrapping_add(v.mod_env.attack_amount_amp_hz);
                            v.mod_env.value_db_oct = self.mod_attack_value(v.mod_env.value_amp_hz);
                            let me = &mut v.mod_env;
                            if me.value_amp_hz >= (1 << 21) {
                                me.value_amp_hz = 1 << 21;
                                me.value_db_oct = 1 << 21;
                                me.state = if me.hold_samples != 0 { ENV_HOLD } else { ENV_RAMP_DOWN };
                            }
                        }
                        ENV_HOLD => {
                            let me = &mut v.mod_env;
                            me.hold_samples -= 1;
                            if me.hold_samples <= 0 { me.state = ENV_RAMP_DOWN; }
                        }
                        ENV_RAMP_DOWN => {
                            let me = &mut v.mod_env;
                            let s = me.ramp_step();
                            me.value_db_oct = me.value_db_oct.wrapping_sub(s);
                            if me.value_db_oct <= me.sustain_value_db_oct {
                                me.value_db_oct = me.sustain_value_db_oct;
                                me.state = ENV_SUSTAIN;
                            }
                        }
                        ENV_RAMP_UP => {
                            let me = &mut v.mod_env;
                            let s = me.ramp_step();
                            me.value_db_oct = me.value_db_oct.wrapping_add(s);
                            if me.value_db_oct >= me.sustain_value_db_oct {
                                me.value_db_oct = me.sustain_value_db_oct;
                                me.state = ENV_SUSTAIN;
                            }
                        }
                        _ => {}
                    }
                    // LFOs
                    if v.lfo1_delay != 0 {
                        v.lfo1_delay -= 1;
                    } else {
                        v.lfo1_count = v.lfo1_count.wrapping_add(v.lfo1_speed as u64) & 0x0000_FFFF_FFFF_FFFF;
                    }
                    if v.lfo2_delay != 0 {
                        v.lfo2_delay -= 1;
                    } else {
                        v.lfo2_count = v.lfo2_count.wrapping_add(v.lfo2_speed as u64) & 0x0000_FFFF_FFFF_FFFF;
                    }
                    let mdb = v.mod_env.value_db_oct;
                    let l1 = int_addr(v.lfo1_count) as usize;
                    let l2 = int_addr(v.lfo2_count) as usize;
                    if v.fixed_modenv_pitch_height != 0 {
                        currentpitch = currentpitch.wrapping_add(((mdb >> 9).wrapping_mul(v.fixed_modenv_pitch_height as i32)) >> 14);
                    }
                    if v.fixed_lfo1_vibrato != 0 {
                        currentpitch = currentpitch.wrapping_add(t.lfotable[l1].wrapping_mul(v.fixed_lfo1_vibrato as i32) >> 17);
                    }
                    if v.fixed_lfo2_vibrato != 0 {
                        currentpitch = currentpitch.wrapping_add(t.lfotable[l2].wrapping_mul(v.fixed_lfo2_vibrato as i32) >> 17);
                    }
                    if v.fixed_modenv_filter_height != 0 {
                        filtercut = filtercut.wrapping_add(((mdb >> 9).wrapping_mul(v.fixed_modenv_filter_height as i32)) >> 5);
                    }
                    if v.fixed_lfo1_filt_mod != 0 {
                        filtercut = filtercut.wrapping_add(t.lfotable[l1].wrapping_mul(v.fixed_lfo1_filt_mod as i32) >> 9);
                    }
                    if v.fixed_lfo1_tremolo != 0 {
                        let trem = t.lfotable[l1].wrapping_mul(v.fixed_lfo1_tremolo as i32) >> 11;
                        if trem < 0 { attenuation = attenuation.wrapping_sub(trem); }
                    }
                    let pf = v.pefe_filter();
                    let ff = v.fmmod_filt();
                    if pf != 0 || ff != 0 {
                        v.filt_oct_target = mdb as f64 / (1i32 << 21) as f64 * pf as f64 / 127.0 * 6.0
                            + t.lfotable[l1] as f64 / 32768.0 * ff as f64 / 127.0 * 3.0;
                    } else {
                        v.filt_oct_target = if mdb < 0 && l1 > 32768 { -0.0 } else { 0.0 };
                    }
                    currentpitch = currentpitch.clamp(0, 0xFFFF);
                    attenuation = attenuation.clamp(0, 0x1FFFFF);
                    filtercut = filtercut.clamp(0, 0x1FFFFF);
                    set_hi16(&mut v.vtft, t.db_to_vol[(attenuation >> 5) as usize] as u16);
                    set_lo16(&mut v.vtft, (filtercut >> 5) as u16);
                    v.set_ptrx_pit_target((t.freqtable[currentpitch as usize] >> 18) as u16);
                }
                // oscillator address and loop
                v.addr = v.addr.wrapping_add((v.cpf_curr_pitch() as u64) << 18);
                if v.addr >= v.loop_end {
                    let ia = int_addr(v.addr)
                        .wrapping_sub(int_addr(v.loop_end).wrapping_sub(int_addr(v.loop_start)))
                        & MEM_MASK;
                    set_int_addr(&mut v.addr, ia);
                }
                let pit = v.ptrx_pit_target();
                set_hi16(&mut v.cpf, pit);
                // emu8k_vol_slide: 1/64 one-pole towards the target
                let target = v.vtft_vol_target() as i32;
                let d = target - v.slide_last;
                if d > 0 { v.slide_last += (d + 63) >> 6; } else if d < 0 { v.slide_last += d >> 6; }
                set_hi16(&mut v.cvcf, v.slide_last as u16);
                let ft = v.vtft_filter_target();
                set_lo16(&mut v.cvcf, ft);
                v.filt_oct_curr = v.filt_oct_target;
            }
            v.ccca = ((v.ccca >> 24) << 24) | int_addr(v.addr);
            set_lo16(&mut v.cpf, fract_addr(v.addr));
            self.voice[c] = v;
        }
        // effects always run, then EQ and the -1.1 dB output scaling
        self.work_reverb_fitted(start, num);
        self.work_chorus(start, num);
        self.work_eq(start, num);
        for x in &mut self.buffer[start * 2..end * 2] {
            *x = ((*x as i64 * 57737) >> 16) as i32;
        }
        self.wc = self.wc.wrapping_add(num as u16);
        self.pos = end;
    }

    pub fn reset_buffer(&mut self) {
        self.pos = 0;
        self.buffer.fill(0);
        self.chorus_in.fill(0);
        self.reverb_in.fill(0);
    }

    // ------------------------------------------------------------------ ports
    /// emu8k_inw (port is the EMU base + offset, e.g. 0x620).
    pub fn inw(&mut self, addr: u16) -> u16 {
        let cv = self.cur_voice;
        let v = &self.voice[cv];
        match addr & 0xF02 {
            0x600 | 0x602 => match self.cur_reg {
                0 => return read16(addr, v.cpf),
                1 => return read16(addr, v.ptrx),
                2 => return read16(addr, v.cvcf),
                3 => return read16(addr, v.vtft),
                4 => return read16(addr, v.z2),
                5 => return read16(addr, v.z1),
                6 => return read16(addr, v.psst),
                7 => return read16(addr, v.csl),
                _ => {}
            },
            0xA00 => match self.cur_reg {
                0 => return read16(addr, v.ccca),
                1 => match cv {
                    9 => return read16(addr, self.hwcf4),
                    10 => return read16(addr, self.hwcf5),
                    13 => return read16(addr, self.hwcf6),
                    14 => return read16(addr, self.hwcf7),
                    20 => return read16(addr, self.smalr),
                    21 => return read16(addr, self.smarr),
                    22 => return read16(addr, self.smalw),
                    23 => return read16(addr, self.smarw),
                    26 => {
                        let val = self.smld_buffer;
                        self.smld_buffer = self.read_mem(self.smalr) as u16;
                        self.smalr = (self.smalr + 1) & MEM_MASK;
                        return val;
                    }
                    29 => return (self.hwcf1 & 0xfe) | (self.hwcf3 & 0x01),
                    30 => {
                        let (h1, h2, h3) = (self.hwcf1, self.hwcf2, self.hwcf3);
                        return ((h2 >> 4) & 0x0e) | (h1 & 0x01)
                            | if h3 & 0x02 != 0 { 0x10 } else { 0 }
                            | if h3 & 0x04 != 0 { 0x40 } else { 0 }
                            | if h3 & 0x08 != 0 { 0x20 } else { 0 }
                            | if h3 & 0x10 != 0 { 0x80 } else { 0 };
                    }
                    31 => return self.hwcf2 & 0x1f,
                    _ => {}
                },
                2 => return self.init1[cv],
                3 => return self.init3[cv],
                4 => return v.envvol,
                5 => return v.dcysusv,
                6 => return v.envval,
                7 => return v.dcysus,
                _ => {}
            },
            0xA02 => match self.cur_reg {
                0 => return read16(addr, v.ccca),
                1 => match cv {
                    9 => return read16(addr, self.hwcf4),
                    10 => return read16(addr, self.hwcf5),
                    13 => return read16(addr, self.hwcf6),
                    14 => return read16(addr, self.hwcf7),
                    20 | 21 => {
                        let r = read16(addr, (if cv == 20 { self.smalr } else { self.smarr }) | self.dmareadbit);
                        self.dmareadbit = 0;
                        return r;
                    }
                    22 | 23 => {
                        let r = read16(addr, (if cv == 22 { self.smalw } else { self.smarw }) | self.dmawritebit);
                        self.dmawritebit = 0;
                        return r;
                    }
                    26 => {
                        let val = self.smrd_buffer;
                        self.smrd_buffer = self.read_mem(self.smarr) as u16;
                        self.smarr = (self.smarr + 1) & MEM_MASK;
                        return val;
                    }
                    27 => return self.wc,
                    _ => {}
                },
                2 => return self.init2[cv],
                3 => return self.init4[cv],
                4 => return v.atkhldv,
                5 => return v.lfo1val,
                6 => return v.atkhld,
                7 => return v.lfo2val,
                _ => {}
            },
            0xE00 => match self.cur_reg {
                0 => return v.ip,
                1 => return v.ifatn,
                2 => return v.pefe,
                3 => return v.fmmod,
                4 => return v.tremfrq,
                5 => return v.fm2frq2,
                6 => return 0xffff,
                7 => return 0x0c | if self.id & 0x0002 != 0 { 0xff02 } else { 0 },
                _ => {}
            },
            0xE02 => {
                self.random_helper = (self.random_helper + 1) & 0x1F;
                return ((((0x80 | self.random_helper) << 8) | (self.cur_reg << 5) | cv as i32) & 0xFFFF) as u16;
            }
            _ => {}
        }
        0xffff
    }

    /// Envelope (re)trigger of a voice — shared by DCYSUSV engine-on and ATKHLDV.
    fn trigger_vol_env(v: &mut Voice) {
        v.vol_env.value_amp_hz = 0;
        v.overshoot_samples = -1;
        v.vol_env.state = if v.vol_env.delay_samples != 0 {
            ENV_DELAY
        } else if v.vol_env.attack_amount_amp_hz == 0 {
            ENV_STOPPED
        } else {
            ENV_ATTACK
        };
    }
    fn trigger_mod_env(v: &mut Voice) {
        v.mod_env.value_amp_hz = 0;
        v.mod_env.value_db_oct = 0;
        v.mod_env.state = if v.mod_env.delay_samples != 0 {
            ENV_DELAY
        } else if v.mod_env.attack_amount_amp_hz == 0 {
            ENV_STOPPED
        } else {
            ENV_ATTACK
        };
    }

    #[inline]
    fn env_delay(val: u16) -> i32 {
        if val & 0x8000 != 0 { 0 } else { (0x8000 - (val as i32 & 0x7FFF)) << 5 }
    }

    /// emu8k_outw: renders up to `wt_pos` first, then applies the write.
    pub fn outw(&mut self, addr: u16, val: u16) {
        self.update();
        let t = tables();
        let cv = self.cur_voice;
        match addr & 0xF02 {
            0x600 | 0x602 => {
                let v = &mut self.voice[cv];
                match self.cur_reg {
                    0 => write16(addr, &mut v.cpf, val),
                    1 => write16(addr, &mut v.ptrx, val),
                    2 => write16(addr, &mut v.cvcf, val),
                    3 => write16(addr, &mut v.vtft, val),
                    4 => write16(addr, &mut v.z2, val),
                    5 => write16(addr, &mut v.z1, val),
                    6 => {
                        write16(addr, &mut v.psst, val);
                        set_int_addr(&mut v.loop_start, v.psst & MEM_MASK);
                        if addr & 2 != 0 {
                            let pan = (v.psst >> 24) as i32;
                            v.vol_l = pan;
                            v.vol_r = 255 - pan;
                        }
                    }
                    7 => {
                        write16(addr, &mut v.csl, val);
                        set_int_addr(&mut v.loop_end, v.csl & MEM_MASK);
                    }
                    _ => {}
                }
            }
            0xA00 => match self.cur_reg {
                0 => {
                    let v = &mut self.voice[cv];
                    write16(addr, &mut v.ccca, val);
                    set_int_addr(&mut v.addr, v.ccca & MEM_MASK);
                }
                1 => match cv {
                    9 => write16(addr, &mut self.hwcf4, val),
                    10 => write16(addr, &mut self.hwcf5, val),
                    13 => write16(addr, &mut self.hwcf6, val),
                    14 => write16(addr, &mut self.hwcf7, val),
                    20 => write16(addr, &mut self.smalr, val),
                    21 => write16(addr, &mut self.smarr, val),
                    22 => write16(addr, &mut self.smalw, val),
                    23 => write16(addr, &mut self.smarw, val),
                    26 => {
                        self.write_mem(self.smalw, val);
                        self.smalw = (self.smalw + 1) & MEM_MASK;
                    }
                    29 => self.hwcf1 = val,
                    30 => self.hwcf2 = val,
                    31 => self.hwcf3 = val,
                    _ => {}
                },
                // INIT1/INIT3: only the legacy reverb engine read these; the
                // fitted reverb/chorus decode the INIT words themselves.
                2 => self.init1[cv] = val,
                3 => {
                    self.init3[cv] = val;
                    if self.init1[0] != 0x03FF {
                        match cv {
                            9 => self.cho_feedback = (val & 0xFF) as i32,
                            12 => self.cho_delay_central = (val & 0x1FFF) as i32,
                            _ => {}
                        }
                    }
                }
                4 => {
                    let v = &mut self.voice[cv];
                    v.envvol = val;
                    v.vol_env.delay_samples = Self::env_delay(val);
                }
                5 => {
                    let hwcf3_force;
                    {
                        let v = &mut self.voice[cv];
                        v.dcysusv = val;
                        let old_on = v.env_engine_on;
                        v.env_engine_on = val & 0x0080 == 0;
                        hwcf3_force = v.env_engine_on && old_on != v.env_engine_on;
                        if hwcf3_force {
                            v.cham_lp = 0.0;
                            v.cham_bp = 0.0;
                            v.lfo1_count = 0;
                            v.lfo2_count = 0;
                            if v.atkhldv & 0x8000 == 0 { Self::trigger_vol_env(v); }
                            if v.atkhld & 0x8000 == 0 { Self::trigger_mod_env(v); }
                        }
                        let sus = ((val >> 8) & 0x7F) as i32;
                        v.vol_env.sustain_value_db_oct = if sus == 0 { 1 << 21 } else { (0x7F - sus) << 14 };
                        v.vol_env.ramp_amount_db_oct = t.decay[(val & 0x7F) as usize];
                        if val & 0x8000 != 0 {
                            let ve = &mut v.vol_env;
                            if ve.state == ENV_DELAY || ve.state == ENV_ATTACK || ve.state == ENV_HOLD {
                                ve.value_db_oct = t.amp_to_db[attack_amp_index(ve.value_amp_hz)] << 5;
                                if ve.value_db_oct > (1 << 21) { ve.value_db_oct = 1 << 21; }
                            }
                            ve.state = if ve.value_db_oct >= ve.sustain_value_db_oct { ENV_RAMP_DOWN } else { ENV_RAMP_UP };
                        }
                    }
                    if hwcf3_force && self.hwcf3 != 0x04 { self.hwcf3 = 0x04; }
                }
                6 => {
                    let v = &mut self.voice[cv];
                    v.envval = val;
                    v.mod_env.delay_samples = Self::env_delay(val);
                }
                7 => {
                    self.voice[cv].dcysus = val;
                    let sus = ((val >> 8) & 0x7F) as i32;
                    self.voice[cv].mod_env.sustain_value_db_oct =
                        if sus == 0 { 0 } else { (1 << 21) - ((0x7F - sus) << 14) };
                    self.voice[cv].mod_env.ramp_amount_db_oct = t.decay[(val & 0x7F) as usize];
                    if val & 0x8000 != 0 {
                        let st = self.voice[cv].mod_env.state;
                        if st == ENV_DELAY || st == ENV_ATTACK || st == ENV_HOLD {
                            let amp = self.voice[cv].mod_env.value_amp_hz;
                            let mut db = self.mod_attack_value(amp);
                            if db >= (1 << 21) { db = (1 << 21) - 1; }
                            self.voice[cv].mod_env.value_db_oct = db;
                        }
                        let me = &mut self.voice[cv].mod_env;
                        me.state = if me.value_db_oct >= me.sustain_value_db_oct { ENV_RAMP_DOWN } else { ENV_RAMP_UP };
                    }
                }
                _ => {}
            },
            0xA02 => match self.cur_reg {
                0 => {
                    let v = &mut self.voice[cv];
                    write16(addr, &mut v.ccca, val);
                    set_int_addr(&mut v.addr, v.ccca & MEM_MASK);
                    let q = (v.ccca >> 28) as usize;
                    v.filt_att = FILTER_ATTEN[q];
                    v.filterq_idx = q as i32;
                }
                1 => match cv {
                    9 => {
                        write16(addr, &mut self.hwcf4, val);
                        if self.init1[0] != 0x03FF {
                            let tmp = (self.hwcf4 & 0x1FFFFF) as i32;
                            self.cho_delay_right = tmp as f64 / 256.0;
                        }
                    }
                    10 => {
                        write16(addr, &mut self.hwcf5, val);
                        if self.init1[0] != 0x03FF {
                            self.cho_lfo_inc = (self.hwcf5 as u64) << 24;
                        }
                    }
                    13 => write16(addr, &mut self.hwcf6, val),
                    14 => write16(addr, &mut self.hwcf7, val),
                    20 => { write16(addr, &mut self.smalr, val & 0xFF); self.dmareadbit = 0x8000; }
                    21 => { write16(addr, &mut self.smarr, val & 0xFF); self.dmareadbit = 0x8000; }
                    22 => write16(addr, &mut self.smalw, val & 0xFF),
                    23 => write16(addr, &mut self.smarw, val & 0xFF),
                    26 => {
                        self.dmawritebit = 0x8000;
                        self.write_mem(self.smarw, val);
                        self.smarw = self.smarw.wrapping_add(1);
                    }
                    _ => {}
                },
                2 => self.init2[cv] = val,
                3 => {
                    self.init4[cv] = val;
                    if self.init1[0] != 0x03FF && cv == 0x3 {
                        self.cho_lfodepth = (val & 0xFF) as f64;
                    }
                }
                4 => {
                    let v = &mut self.voice[cv];
                    v.atkhldv = val;
                    let ve = &mut v.vol_env;
                    ve.attack_samples = t.attack_to_samples[(val & 0x7F) as usize];
                    ve.attack_amount_amp_hz = if ve.attack_samples == 0 { 0 } else { (1 << 21) / ve.attack_samples };
                    ve.hold_samples = 4096 * (0x7F - ((val >> 8) & 0x7F) as i32);
                    if val & 0x8000 == 0 && v.env_engine_on {
                        v.lfo1_count = 0;
                        v.lfo2_count = 0;
                        Self::trigger_vol_env(v);
                    }
                }
                5 => {
                    let v = &mut self.voice[cv];
                    v.lfo1val = val;
                    v.lfo1_delay = Self::env_delay(val);
                }
                6 => {
                    let v = &mut self.voice[cv];
                    v.atkhld = val;
                    let me = &mut v.mod_env;
                    me.attack_samples = t.attack_to_samples[(val & 0x7F) as usize];
                    me.attack_amount_amp_hz = if me.attack_samples == 0 { 0 } else { (1 << 21) / me.attack_samples };
                    me.hold_samples = 4096 * (0x7F - ((val >> 8) & 0x7F) as i32);
                    if val & 0x8000 == 0 && v.env_engine_on { Self::trigger_mod_env(v); }
                }
                7 => {
                    let v = &mut self.voice[cv];
                    v.lfo2val = val;
                    v.lfo2_delay = Self::env_delay(val);
                }
                _ => {}
            },
            0xE00 => {
                let v = &mut self.voice[cv];
                match self.cur_reg {
                    0 => {
                        v.ip = val;
                        v.set_ptrx_pit_target((t.freqtable[val as usize] >> 18) as u16);
                    }
                    1 => {
                        v.ifatn = val;
                        let att = (val & 0xFF) as i32;
                        let filt = (val >> 8) as i32;
                        v.initial_att = (att << 21) / 0xFF;
                        set_hi16(&mut v.vtft, t.attentable[att as usize] as u16);
                        v.initial_filter = (filt << 21) / 0xFF;
                        let ft = if filt == 0xFF { 0xFFFF } else { (v.initial_filter >> 5) as u16 };
                        set_lo16(&mut v.vtft, ft);
                    }
                    2 => {
                        v.pefe = val;
                        v.fixed_modenv_filter_height = fixed_depth(val as u8 as i8);
                        v.fixed_modenv_pitch_height = fixed_depth((val >> 8) as u8 as i8);
                    }
                    3 => {
                        v.fmmod = val;
                        v.fixed_lfo1_filt_mod = fixed_depth(val as u8 as i8);
                        v.fixed_lfo1_vibrato = fixed_depth((val >> 8) as u8 as i8);
                    }
                    4 => {
                        v.tremfrq = val;
                        v.lfo1_speed = t.lfofreqtospeed[(val & 0xFF) as usize];
                        v.fixed_lfo1_tremolo = fixed_depth((val >> 8) as u8 as i8);
                    }
                    5 => {
                        v.fm2frq2 = val;
                        v.lfo2_speed = t.lfofreqtospeed[(val & 0xFF) as usize];
                        v.fixed_lfo2_vibrato = fixed_depth((val >> 8) as u8 as i8);
                    }
                    7 => self.id = val,
                    _ => {}
                }
            }
            0xE02 => {
                self.cur_voice = (val & 31) as usize;
                self.cur_reg = ((val >> 5) & 7) as i32;
            }
            _ => {}
        }
    }

    pub fn outb(&mut self, addr: u16, val: u8) {
        if addr & 1 != 0 { self.outw(addr & !1, (val as u16) << 8) } else { self.outw(addr, val as u16) }
    }
}

// ---------------------------------------------------------------------------
// Emu8000Box: one-block (980 frame) latency wrapper with frame-exact writes.
// ---------------------------------------------------------------------------
#[derive(Clone, Copy)]
struct PendingWrite { offset: usize, port: u16, value: u16, is_byte: bool }

pub struct ChipBox {
    emu: Emu8k,
    pending: Vec<PendingWrite>,
    fifo: Vec<i32>,
    fifo_pos: usize,
    frame_in_block: usize,
    have_block: bool,
}

pub const BOX_LATENCY: u32 = WTBUFLEN as u32;

impl ChipBox {
    pub fn new(rom_words: &[i16], ram_kb: i32) -> Self {
        ChipBox {
            emu: Emu8k::new(rom_words, ram_kb),
            pending: Vec::with_capacity(4096),
            fifo: Vec::with_capacity(WTBUFLEN * 2),
            fifo_pos: 0,
            frame_in_block: 0,
            have_block: false,
        }
    }
    pub fn ram_mut(&mut self) -> &mut [i16] { self.emu.ram_mut() }

    pub fn port_write(&mut self, port: u16, value: u16, is_byte: bool) {
        self.pending.push(PendingWrite { offset: self.frame_in_block, port, value, is_byte });
    }

    fn apply_pending(&mut self) {
        // drain without reallocating: the writes are applied at their frame
        for i in 0..self.pending.len() {
            let w = self.pending[i];
            self.emu.wt_pos = w.offset;
            if w.is_byte { self.emu.outb(w.port, w.value as u8) } else { self.emu.outw(w.port, w.value) }
        }
        self.pending.clear();
    }

    pub fn port_read(&mut self, port: u16) -> u16 {
        self.apply_pending();
        self.emu.wt_pos = self.frame_in_block;
        self.emu.update();
        self.emu.inw(port)
    }

    fn flush_block(&mut self) {
        self.apply_pending();
        self.emu.wt_pos = WTBUFLEN;
        self.emu.update();
        self.fifo.clear();
        self.fifo.extend_from_slice(&self.emu.buffer[..WTBUFLEN * 2]);
        self.fifo_pos = 0;
        self.have_block = true;
        self.emu.reset_buffer();
    }

    #[inline]
    pub fn render_frame(&mut self) -> (i32, i32) {
        let out = if self.have_block && self.fifo_pos + 1 < self.fifo.len() {
            let l = self.fifo[self.fifo_pos];
            let r = self.fifo[self.fifo_pos + 1];
            self.fifo_pos += 2;
            (l, r)
        } else {
            (0, 0)
        };
        self.frame_in_block += 1;
        if self.frame_in_block == WTBUFLEN {
            self.flush_block();
            self.frame_in_block = 0;
        }
        out
    }
}
