#!/bin/sh
# Parity matrix: reference C++ AWE32Emu vs awe32emu_rs, byte-compare outputs.
# usage: parity.sh <ref-binary> <rust-binary> <fixtures-dir>
REF=$1; RS=$2; FX=$3
cd "$FX" || exit 2
pass=0; fail=0
check() { # name, file-a, file-b
    if cmp -s "$2" "$3"; then pass=$((pass+1)); echo "PASS $1"; else fail=$((fail+1)); echo "FAIL $1"; fi
}
run() { # name, args...
    n=$1; shift
    "$REF" "$@" --wav "ref_$n.wav" >/dev/null 2>&1
    "$RS"  "$@" --wav "rs_$n.wav"  >/dev/null 2>&1
    check "$n" "ref_$n.wav" "rs_$n.wav"
}
for drv in win95 dos sdk; do
  for song in song.mid song.xmi; do
    run "${drv}_${song}" "$song" --rom rom.raw --sf bank.sf2 --driver $drv
  done
  run "${drv}_dumprom" song.mid --rom rom_dump.raw --sf bank.sf2 --driver $drv
  run "${drv}_rombank" song.mid --rom rom.raw --rombank romdesc.sf2 --sf bank.sf2@8 --driver $drv
  run "${drv}_romonly" song.xmi --rom rom.raw --rombank romdesc.sf2 --driver $drv
  run "${drv}_conf"    song.mid --rom rom.raw --sf bank.sf2 --conf test.conf --driver $drv
  run "${drv}_tracks"  song.mid --rom rom.raw --sf bank.sf2 --tracks -10,-2 --master-volume 70 --driver $drv
  run "${drv}_sbk"     song.mid --rom rom.raw --sf bank.sbk --driver $drv
  run "${drv}_sbklay"  song.xmi --rom rom.raw --sf bank.sf2 --sbk bank.sbk --driver $drv
  run "${drv}_ram"     song.mid --rom rom.raw --sf bank.sf2 --ram 512 --driver $drv
done
# fallback sine (no banks) - dos/sdk only (win95 uses the unported float core)
for drv in dos sdk; do run "${drv}_nobank" song.mid --rom rom.raw --driver $drv; done
# trace + replay + note dump
for drv in win95 dos; do
  "$REF" song.mid --rom rom.raw --sf bank.sf2 --driver $drv --trace ref_$drv.trc --dump-notes ref_$drv.csv --wav ref_tr_$drv.wav >/dev/null 2>&1
  "$RS"  song.mid --rom rom.raw --sf bank.sf2 --driver $drv --trace rs_$drv.trc  --dump-notes rs_$drv.csv  --wav rs_tr_$drv.wav  >/dev/null 2>&1
  check "trace_$drv"     ref_$drv.trc rs_$drv.trc
  check "dram_$drv"      ref_$drv.trc.dram.raw rs_$drv.trc.dram.raw
  check "dumpnotes_$drv" ref_$drv.csv rs_$drv.csv
  check "tracewav_$drv"  ref_tr_$drv.wav rs_tr_$drv.wav
  "$REF" --replay ref_$drv.trc --rom rom.raw --wav ref_rp_$drv.wav >/dev/null 2>&1
  "$RS"  --replay ref_$drv.trc --rom rom.raw --wav rs_rp_$drv.wav  >/dev/null 2>&1
  check "replay_$drv" ref_rp_$drv.wav rs_rp_$drv.wav
done
# SF2 export
# (the output path is embedded as INAM, so both write the same relative name)
mkdir -p ref rs
for d in ref rs; do
  b=$REF; [ $d = rs ] && b=$RS
  (cd $d && "$b" --rom ../rom.raw --rombank ../romdesc.sf2 --sf ../bank.sf2 --export-sf2 exp.sf2 >/dev/null 2>&1)
done
check export_sf2 ref/exp.sf2 rs/exp.sf2
# the exported bank must itself load and render identically
run export_play song.mid --rom rom.raw --sf rs/exp.sf2 --driver win95
echo "passed $pass, failed $fail"
[ "$fail" -eq 0 ]
