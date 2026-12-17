#!/bin/bash
# sweep.sh NAME KEY [SHIFT]: from the 3.6 s snapshot, press KEY (with SHIFT 0x37 held if 3rd arg)
cd "${OX2_DIR:?work dir holding key.toml}"
n=$1; k=$2; s=$3
if [ -z "$s" ]; then
  printf '3750ms key %s down\n4050ms key %s up\n' $k $k > sc_$n.txt
else
  printf '3750ms key 0x37 down\n3800ms key %s down\n4000ms key %s up\n4050ms key 0x37 up\n' $k $k > sc_$n.txt
fi
${EMU_XY:?emu-xy binary} run key.toml --restore "${OX2_SNAP:?3.6 s snapshot}" --scenario sc_$n.txt --out r_$n > r_$n.log 2>&1
