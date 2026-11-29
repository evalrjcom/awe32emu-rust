#!/usr/bin/env python3
"""Synthetic test fixtures for awe32emu_rs parity tests (no Creative data).

Writes into the output directory:
  rom.raw        1 MB synthetic wave ROM
  rom_dump.raw   same ROM with the AWE-DUMP leading word ("M1GM" tag at words 3/4)
  bank.sf2       SF2 bank: GM-ish presets, layers, exclusive drums, bank 8 variation
  romdesc.sf2    SF2 that only describes ROM samples (for --rombank)
  song.mid       SMF type 1 exercising controllers, RPN, sustain, bends, voice stealing
  song.xmi       XMI with the same kind of material
  test.conf      channel conf (cc/program/bend/master_volume/trigger_mute)
"""
import struct, sys, os, math, random

out = sys.argv[1] if len(sys.argv) > 1 else "fixtures"
os.makedirs(out, exist_ok=True)
rng = random.Random(1234)

# ------------------------------------------------------------------ ROM
ROM_WORDS = 0x80000
rom = [0] * ROM_WORDS
def put_wave(start, n, fn):
    for i in range(n):
        rom[start + i] = max(-32768, min(32767, int(fn(i))))
put_wave(0x1000, 4096, lambda i: 20000 * math.sin(2 * math.pi * i / 64))
put_wave(0x3000, 4096, lambda i: 16000 * ((i % 100) / 50.0 - 1))
put_wave(0x5000, 8000, lambda i: rng.randint(-12000, 12000) * math.exp(-i / 2000))
put_wave(0x8000, 4096, lambda i: 18000 * math.sin(2 * math.pi * i / 37) * math.sin(2 * math.pi * i / 512))
for i in range(0x10000, ROM_WORDS):  # deterministic background so stray reads are audible
    rom[i] = ((i * 2654435761) >> 16 & 0xFFF) - 0x800
with open(os.path.join(out, "rom.raw"), "wb") as f:
    f.write(struct.pack("<%dh" % ROM_WORDS, *rom))
dump = [0x0000] + rom[:]
dump[3], dump[4] = 0x314D, 0x474D
with open(os.path.join(out, "rom_dump.raw"), "wb") as f:
    f.write(struct.pack("<%dH" % len(dump), *[w & 0xFFFF for w in dump]))

# ------------------------------------------------------------------ SF2 writer
def chunk(tag, data):
    pad = b"\0" if len(data) & 1 else b""
    return tag + struct.pack("<I", len(data)) + data + pad
def lst(tag, *subs):
    return chunk(b"LIST", tag + b"".join(subs))
def name20(s):
    return s.encode()[:19].ljust(20, b"\0")

G = dict(startAddrsOffset=0, endAddrsOffset=1, startloopAddrsOffset=2, endloopAddrsOffset=3,
         modLfoToPitch=5, vibLfoToPitch=6, modEnvToPitch=7, initialFilterFc=8, initialFilterQ=9,
         modLfoToFilterFc=10, modEnvToFilterFc=11, modLfoToVolume=13, chorusEffectsSend=15,
         reverbEffectsSend=16, pan=17, delayModLFO=21, freqModLFO=22, delayVibLFO=23, freqVibLFO=24,
         delayModEnv=25, attackModEnv=26, holdModEnv=27, decayModEnv=28, sustainModEnv=29,
         releaseModEnv=30, keynumToModEnvHold=31, keynumToModEnvDecay=32, delayVolEnv=33,
         attackVolEnv=34, holdVolEnv=35, decayVolEnv=36, sustainVolEnv=37, releaseVolEnv=38,
         keynumToVolEnvHold=39, keynumToVolEnvDecay=40, instrument=41, keyRange=43, velRange=44,
         initialAttenuation=48, coarseTune=51, fineTune=52, sampleID=53, sampleModes=54,
         scaleTuning=56, exclusiveClass=57, overridingRootKey=58)

def gen(op, val):
    if op in ("keyRange", "velRange"):
        lo, hi = val
        return struct.pack("<HBB", G[op], lo, hi)
    return struct.pack("<Hh", G[op], val)

def build_sf2(path, samples, smpl_words, instruments, presets, rom_name=None):
    """samples: (name, start, end, ls, le, rate, key, corr, type)
    instruments: (name, [zone gens list]); presets: (name, prog, bank, [zone gens])."""
    info = [chunk(b"ifil", struct.pack("<HH", 2, 1)), chunk(b"isng", b"EMU8000\0"),
            chunk(b"INAM", b"synthetic test bank\0")]
    if rom_name:
        info.append(chunk(b"irom", rom_name.encode() + b"\0\0"))
        info.append(chunk(b"iver", struct.pack("<HH", 1, 0)))
    sdta = lst(b"sdta", chunk(b"smpl", struct.pack("<%dh" % len(smpl_words), *smpl_words)))
    phdr = b""; pbag = b""; pgen = b""
    nb = 0; ng = 0
    for (nm, prog, bank, zones) in presets:
        phdr += name20(nm) + struct.pack("<HHHIII", prog, bank, nb, 0, 0, 0)
        for z in zones:
            pbag += struct.pack("<HH", ng, 0); nb += 1
            for g in z: pgen += g; ng += 1
    phdr += name20("EOP") + struct.pack("<HHHIII", 0, 0, nb, 0, 0, 0)
    pbag += struct.pack("<HH", ng, 0)
    pgen += struct.pack("<Hh", 0, 0)
    inst = b""; ibag = b""; igen = b""
    nb = 0; ng = 0
    for (nm, zones) in instruments:
        inst += name20(nm) + struct.pack("<H", nb)
        for z in zones:
            ibag += struct.pack("<HH", ng, 0); nb += 1
            for g in z: igen += g; ng += 1
    inst += name20("EOI") + struct.pack("<H", nb)
    ibag += struct.pack("<HH", ng, 0)
    igen += struct.pack("<Hh", 0, 0)
    shdr = b""
    for (nm, s, e, ls, le, rate, key, corr, typ) in samples:
        shdr += name20(nm) + struct.pack("<IIIIIBbHH", s, e, ls, le, rate, key, corr, 0, typ)
    shdr += name20("EOS") + struct.pack("<IIIIIBbHH", 0, 0, 0, 0, 0, 0, 0, 0, 0)
    pdta = lst(b"pdta", chunk(b"phdr", phdr), chunk(b"pbag", pbag), chunk(b"pmod", b"\0" * 10),
               chunk(b"pgen", pgen), chunk(b"inst", inst), chunk(b"ibag", ibag), chunk(b"imod", b"\0" * 10),
               chunk(b"igen", igen), chunk(b"shdr", shdr))
    body = b"sfbk" + lst(b"INFO", *info) + sdta + pdta
    with open(path, "wb") as f:
        f.write(chunk(b"RIFF", body))

# ---- RAM bank
words = []
samples = []
def add_sample(name, data, loop, rate, key, corr=0):
    start = len(words)
    words.extend(data)
    end = len(words)
    words.extend([0] * 46)
    ls, le = (start + loop[0], start + loop[1]) if loop else (start, end)
    samples.append((name, start, end, ls, le, rate, key, corr, 1))
add_sample("sine", [int(24000 * math.sin(2 * math.pi * i / 64)) for i in range(2048)], (64, 64 * 31), 44100, 69 - 12 * 0 + 0, 0)
add_sample("saw", [int(15000 * ((i % 128) / 64.0 - 1)) for i in range(4096)], (128, 128 * 30), 32000, 60, 7)
add_sample("noise", [int(rng.randint(-20000, 20000) * math.exp(-i / 1500.0)) for i in range(6000)], None, 22050, 60)
add_sample("tail", [int(20000 * math.sin(2 * math.pi * i / 50) * (1 if i < 1500 else math.exp(-(i - 1500) / 300.0))) for i in range(3000)], (100, 1100), 44100, 64, -12)

F = lambda **kw: [gen(k, v) for k, v in kw.items()]
instruments = [
    ("I_sine", [F(keyRange=(0, 127), attackVolEnv=-7973, decayVolEnv=-1200, sustainVolEnv=200, releaseVolEnv=-1800,
                  initialFilterFc=9000, initialFilterQ=60, modEnvToFilterFc=-2400, attackModEnv=-2000, decayModEnv=0,
                  sustainModEnv=500, vibLfoToPitch=30, delayVibLFO=-4000, freqVibLFO=100, sampleModes=1, sampleID=0)]),
    ("I_saw", [F(keyRange=(0, 63), velRange=(0, 90), sampleModes=1, sampleID=1, releaseVolEnv=-3000, holdVolEnv=-5000,
                 initialFilterFc=6000, modLfoToFilterFc=1200, freqModLFO=-500, keynumToVolEnvDecay=50, decayVolEnv=1000,
                 sustainVolEnv=300),
               F(keyRange=(0, 63), velRange=(91, 127), sampleModes=1, sampleID=1, coarseTune=12, fineTune=-30, initialAttenuation=30),
               F(keyRange=(64, 127), sampleModes=1, sampleID=0, overridingRootKey=57, scaleTuning=50, releaseVolEnv=-1000)]),
    ("I_noise", [F(keyRange=(35, 41), sampleModes=0, sampleID=2, releaseVolEnv=-4000, pan=-300),
                 F(keyRange=(42, 42), sampleModes=0, sampleID=2, exclusiveClass=1, coarseTune=24, decayVolEnv=-2400, sustainVolEnv=1000),
                 F(keyRange=(46, 46), sampleModes=0, sampleID=2, exclusiveClass=1, coarseTune=20, releaseVolEnv=0),
                 F(keyRange=(43, 81), sampleModes=0, sampleID=2, coarseTune=-12, pan=400)]),
    ("I_pad", [F(modLfoToVolume=60, delayModLFO=-2000, freqModLFO=200, modLfoToPitch=-20, chorusEffectsSend=500,
                 reverbEffectsSend=700, attackVolEnv=0, releaseVolEnv=1200),     # global zone
               F(keyRange=(0, 127), sampleModes=3, sampleID=3, modEnvToPitch=100, delayModEnv=-3000, holdModEnv=-3000,
                 keynumToModEnvHold=20, keynumToModEnvDecay=-20, decayModEnv=-1000, sustainModEnv=1000,
                 delayVolEnv=-5000, keynumToVolEnvHold=30, startAddrsOffset=10, endloopAddrsOffset=-4)]),
]
presets = [
    ("Piano", 0, 0, [F(reverbEffectsSend=200, chorusEffectsSend=300, pan=-200, instrument=0)]),
    ("Layer", 1, 0, [F(pan=-500, fineTune=7, instrument=0), F(pan=500, initialAttenuation=60, instrument=1)]),
    ("Pad", 2, 0, [F(instrument=3)]),
    ("Saw", 3, 0, [F(keyRange=(0, 100), instrument=1)]),
    ("Var", 0, 8, [F(coarseTune=-12, instrument=1)]),
    ("Drums", 0, 128, [F(instrument=2)]),
]
build_sf2(os.path.join(out, "bank.sf2"), samples, words, instruments, presets)

# ---- ROM-describing bank (sample offsets are ROM word addresses, type ROM)
rs = [("rsine", 0x1000, 0x1000 + 4096, 0x1000 + 64, 0x1000 + 64 * 60, 44100, 69, 0, 0x8001),
      ("rsaw", 0x3000, 0x3000 + 4096, 0x3000 + 100, 0x3000 + 100 * 39, 44100, 57, 0, 0x8001),
      ("rnoise", 0x5000, 0x5000 + 8000, 0x5000, 0x5000 + 8000, 44100, 60, 0, 0x8001)]
rinst = [("R_sine", [F(sampleModes=1, sampleID=0, releaseVolEnv=-1500)]),
         ("R_saw", [F(sampleModes=1, sampleID=1, initialFilterFc=7000)]),
         ("R_noise", [F(sampleModes=0, sampleID=2)])]
rpre = [("RomPiano", 0, 0, [F(instrument=0)]), ("RomSaw", 4, 0, [F(instrument=1)]),
        ("RomKit", 0, 128, [F(keyRange=(30, 90), instrument=2)])]
build_sf2(os.path.join(out, "romdesc.sf2"), rs, [], rinst, rpre, rom_name="1MGM")


# ---- SF1 (.sbk) bank: 16-byte shdr + snam; two ROM samples first, then own samples from 0
def build_sf1(path):
    own = []
    def addw(data):
        st = len(own); own.extend(data); en = len(own); own.extend([0] * 46); return st, en
    s1 = addw([int(22000 * math.sin(2 * math.pi * i / 80)) for i in range(3000)])
    s2 = addw([int(rng.randint(-15000, 15000) * math.exp(-i / 800.0)) for i in range(4000)])
    shdr = struct.pack("<IIII", 0x1000, 0x1000 + 4096, 0x1000 + 64, 0x1000 + 64 * 60)
    shdr += struct.pack("<IIII", 0x3000, 0x3000 + 4096, 0x3000 + 100, 0x3000 + 3900)
    shdr += struct.pack("<IIII", s1[0], s1[1], s1[0] + 80, s1[0] + 80 * 30)
    shdr += struct.pack("<IIII", s2[0], s2[1], s2[0], s2[1])
    snam = b"".join(name20(n) for n in ["rsine", "rsaw", "own_sine", "own_noise"])
    def g(op, v): return struct.pack("<Hh", op, v)
    def gr(op, lo, hi): return struct.pack("<HBB", op, lo, hi)
    # SF1 units differ from SF2; the values only need to exercise the converters
    insts = [("S_romsine", [[g(55, 6900), g(48, 120), g(38, 400), g(36, 1000), g(37, 64), g(8, 90), g(54, 1), g(53, 0)]]),
             ("S_own", [[gr(43, 0, 59), g(55, 6000), g(54, 1), g(53, 2), g(48, 110), g(16, 40), g(15, 20), g(17, -30)],
                        [gr(43, 60, 127), g(58, 64), g(54, 1), g(53, 1), g(34, 300), g(26, 200), g(11, 50)]]),
             ("S_kit", [[gr(43, 35, 81), g(54, 0), g(53, 3), g(57, 2), g(48, 121), g(51, 5)]])]
    pres = [("SbkPiano", 0, 0, [[g(48, 120), g(41, 0)]]), ("SbkOwn", 1, 0, [[g(41, 1)]]),
            ("SbkKit", 0, 128, [[g(48, 127), g(41, 2)]])]
    phdr = pbag = pgen = b""; nb = ng = 0
    for nm, prog, bank, zones in pres:
        phdr += name20(nm) + struct.pack("<HHHIII", prog, bank, nb, 0, 0, 0)
        for z in zones:
            pbag += struct.pack("<HH", ng, 0); nb += 1
            for x in z: pgen += x; ng += 1
    phdr += name20("EOP") + struct.pack("<HHHIII", 0, 0, nb, 0, 0, 0)
    pbag += struct.pack("<HH", ng, 0); pgen += struct.pack("<Hh", 0, 0)
    inst = ibag = igen = b""; nb = ng = 0
    for nm, zones in insts:
        inst += name20(nm) + struct.pack("<H", nb)
        for z in zones:
            ibag += struct.pack("<HH", ng, 0); nb += 1
            for x in z: igen += x; ng += 1
    inst += name20("EOI") + struct.pack("<H", nb)
    ibag += struct.pack("<HH", ng, 0); igen += struct.pack("<Hh", 0, 0)
    info = lst(b"INFO", chunk(b"ifil", struct.pack("<HH", 1, 0)), chunk(b"INAM", b"synthetic sbk\0"))
    sdta = lst(b"sdta", chunk(b"snam", snam), chunk(b"smpl", struct.pack("<%dh" % len(own), *own)))
    pdta = lst(b"pdta", chunk(b"phdr", phdr), chunk(b"pbag", pbag), chunk(b"pgen", pgen), chunk(b"inst", inst),
               chunk(b"ibag", ibag), chunk(b"igen", igen), chunk(b"shdr", shdr))
    with open(path, "wb") as f:
        f.write(chunk(b"RIFF", b"sfbk" + info + sdta + pdta))
build_sf1(os.path.join(out, "bank.sbk"))

# ------------------------------------------------------------------ MIDI
def vlq(n):
    b = [n & 0x7F]; n >>= 7
    while n: b.append(0x80 | (n & 0x7F)); n >>= 7
    return bytes(reversed(b))
def track(evs):
    evs = sorted(evs, key=lambda e: e[0])
    data = b""; t = 0
    for (tick, raw) in evs:
        data += vlq(tick - t) + raw; t = tick
    data += vlq(0) + b"\xFF\x2F\x00"
    return b"MTrk" + struct.pack(">I", len(data)) + data
def ev(t, *b): return (t, bytes(b))

TPQ = 96
t0 = [ev(0, 0xFF, 0x51, 3, 0x07, 0xA1, 0x20), ev(TPQ * 8, 0xFF, 0x51, 3, 0x06, 0x1A, 0x80)]
t1 = []
# ch0 piano: controllers + RPN bend range + sustain + bends
t1 += [ev(0, 0xC0, 0), ev(0, 0xB0, 7, 100), ev(0, 0xB0, 10, 30), ev(0, 0xB0, 91, 60), ev(0, 0xB0, 93, 40)]
for i, n in enumerate([60, 64, 67, 72]):
    t1 += [ev(i * 24, 0x90, n, 70 + i * 10), ev(i * 24 + 180, 0x80, n, 0)]
t1 += [ev(TPQ * 2 + k * 4, 0xE0, 0, 64 + k) for k in range(0, 60, 3)]
t1 += [ev(TPQ * 3, 0xB0, 101, 0), ev(TPQ * 3, 0xB0, 100, 0), ev(TPQ * 3 + 1, 0xB0, 6, 12), ev(TPQ * 3 + 2, 0xB0, 101, 127), ev(TPQ * 3 + 2, 0xB0, 100, 127)]
t1 += [ev(TPQ * 3 + 10, 0x90, 55, 100), ev(TPQ * 3 + 20, 0xE0, 0x7F, 0x7F), ev(TPQ * 4, 0xE0, 0, 0), ev(TPQ * 4 + 40, 0xE0, 0, 64), ev(TPQ * 4 + 50, 0x80, 55, 0)]
t1 += [ev(TPQ * 5, 0xB0, 64, 127)] + [ev(TPQ * 5 + k * 8, 0x90, 48 + k, 90) for k in range(6)] + \
      [ev(TPQ * 5 + k * 8 + 4, 0x90, 48 + k, 0) for k in range(6)] + [ev(TPQ * 6 + 20, 0xB0, 64, 0)]
t1 += [ev(TPQ * 6 + k * 6, 0xB0, 11, 127 - k * 6) for k in range(20)]
t1 += [ev(TPQ * 7, 0xB0, 1, 100), ev(TPQ * 7, 0xD0, 90), ev(TPQ * 7, 0x90, 62, 110), ev(TPQ * 8, 0x80, 62, 0), ev(TPQ * 8, 0xB0, 1, 0), ev(TPQ * 8, 0xD0, 0)]
# ch1 layered burst -> voice stealing
t1 += [ev(0, 0xC1, 1), ev(0, 0xB1, 10, 100)]
for k in range(40):
    t1 += [ev(TPQ * 2 + k * 3, 0x91, 30 + k * 2, 40 + k * 2), ev(TPQ * 2 + k * 3 + 200 + (k % 7) * 9, 0x81, 30 + k * 2, 0)]
t1 += [ev(TPQ * 5, 0xB1, 10, 10), ev(TPQ * 5 + 30, 0xB1, 10, 120), ev(TPQ * 5 + 40, 0xB1, 7, 60)]
t1 += [ev(TPQ * 5 + 50, 0x91, 66, 80), ev(TPQ * 6, 0xB1, 123, 0), ev(TPQ * 6 + 10, 0x91, 67, 80), ev(TPQ * 6 + 20, 0xB1, 120, 0)]
# ch2 bank select variation + missing program fallbacks
t1 += [ev(0, 0xB2, 0, 8), ev(0, 0xC2, 0), ev(10, 0x92, 50, 100), ev(150, 0x82, 50, 0),
       ev(200, 0xC2, 5), ev(210, 0x92, 52, 90), ev(400, 0x82, 52, 0),
       ev(420, 0xB2, 0, 0), ev(420, 0xC2, 99), ev(430, 0x92, 54, 90), ev(600, 0x82, 54, 0)]
# ch3 pad + saw split, reset controllers
t1 += [ev(0, 0xC3, 2), ev(TPQ, 0x93, 60, 100), ev(TPQ * 4, 0x83, 60, 0),
       ev(TPQ * 4, 0xC3, 3), ev(TPQ * 4, 0x93, 40, 60), ev(TPQ * 4, 0x93, 45, 120), ev(TPQ * 4, 0x93, 80, 100),
       ev(TPQ * 5, 0xB3, 121, 0), ev(TPQ * 5 + 5, 0xB3, 7, 30), ev(TPQ * 6, 0x83, 40, 0), ev(TPQ * 6, 0x83, 45, 0), ev(TPQ * 6, 0x83, 80, 0)]
t2 = []
# ch9 drums with exclusive hi-hats
for k in range(24):
    tt = k * 24
    t2 += [ev(tt, 0x99, 42 if k % 4 else 46, 100), ev(tt + 12, 0x89, 42 if k % 4 else 46, 0)]
    if k % 4 == 0: t2 += [ev(tt, 0x99, 36, 120), ev(tt + 20, 0x89, 36, 0)]
    if k % 4 == 2: t2 += [ev(tt, 0x99, 60, 90), ev(tt + 20, 0x89, 60, 0)]
t2 += [ev(TPQ * 7, 0xB9, 119, 0), ev(TPQ * 7 + 4, 0x99, 38, 100)]  # trigger_mute hook
smf = b"MThd" + struct.pack(">IHHH", 6, 1, 3, TPQ) + track(t0) + track(t1) + track(t2)
with open(os.path.join(out, "song.mid"), "wb") as f:
    f.write(smf)

# ------------------------------------------------------------------ XMI (120 Hz ticks, notes carry durations)
xe = []
def xint(n):
    b = b""
    while n > 127: b += b"\x7F"; n -= 127
    return b + bytes([n]) if n else b
data = b""
items = [(0, bytes([0xC0, 1])), (0, bytes([0xB0, 7, 110])), (0, bytes([0xC1, 2])), (0, bytes([0xB9, 7, 127]))]
for k in range(16):
    items.append((k * 15, bytes([0x90, 48 + (k * 5) % 24, 100]) + vlq(40 + k)))
    items.append((k * 15 + 3, bytes([0x99, 36 + (k % 3) * 6, 110]) + vlq(10)))
items += [(60, bytes([0x91, 60, 90]) + vlq(200)), (100, bytes([0xE1, 0, 80])), (150, bytes([0xE1, 0, 64])),
          (200, bytes([0xB0, 10, 0])), (230, bytes([0xB0, 10, 127])), (260, bytes([0xD0, 60])),
          (270, bytes([0xB1, 64, 127])), (275, bytes([0x91, 64, 100]) + vlq(5)), (320, bytes([0xB1, 64, 0])),
          (330, bytes([0xF0]) + vlq(3) + b"\x41\x10\xF7"), (340, bytes([0xFF, 0x2F, 0]))]
items.sort(key=lambda x: x[0])
t = 0
for (tick, raw) in items:
    data += xint(tick - t) + raw; t = tick
evnt = b"EVNT" + struct.pack(">I", len(data)) + data + (b"\0" if len(data) & 1 else b"")
form_xmid = b"FORM" + struct.pack(">I", 4 + len(evnt)) + b"XMID" + evnt
cat = b"CAT " + struct.pack(">I", 4 + len(form_xmid)) + b"XMID" + form_xmid
xdir = b"FORM" + struct.pack(">I", 14) + b"XDIR" + b"INFO" + struct.pack(">I", 2) + b"\x01\x00"
with open(os.path.join(out, "song.xmi"), "wb") as f:
    f.write(xdir + cat)

with open(os.path.join(out, "test.conf"), "w") as f:
    f.write("# synthetic channel setup\ncc 7 90\ncc 91 30   # reverb\ncc 93 20\nprogram 1\nbend 8400\nmaster_volume 100\ntrigger_mute 1\n")
print("fixtures written to", out)
