#!/bin/bash
# esweep.sh NAME PAGEKEY|- enc|knob N : select page, then turn encoder N (+4 x3, then -4 x6) or set knob N
cd "${OX2_DIR:?work dir holding key.toml}"
n=$1; p=$2; t=$3; i=$4
: > sc_$n.txt
[ "$p" != "-" ] && printf '3720ms key %s down\n3760ms key %s up\n' $p $p >> sc_$n.txt
if [ $t = enc ]; then
  printf '3800ms enc %s 4\n3850ms enc %s 4\n3900ms enc %s 4\n4100ms enc %s -4\n4150ms enc %s -4\n4200ms enc %s -4\n4250ms enc %s -4\n4300ms enc %s -4\n4320ms enc %s -4\n' $i $i $i $i $i $i $i $i $i >> sc_$n.txt
else
  printf '3800ms knob %s 49152\n4100ms knob %s 8192\n' $i $i >> sc_$n.txt
fi
${EMU_XY:?emu-xy binary} run key.toml --restore "${OX2_SNAP:?3.6 s snapshot}" --scenario sc_$n.txt --out r_$n > r_$n.log 2>&1
