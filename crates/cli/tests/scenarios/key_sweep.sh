#!/bin/sh
# One point of a note-time sweep: whether a note pressed at a given time sounds.
# Key 0x21 (C4) down at KEY_US guest microseconds, up 200 ms later, from an [os] snapshot;
# prints "<KEY_US> peak <hex> end <how>": the os_report.txt io line's audio peak over the
# audio slots (0, 1) since the restore (the snapshot is silent, so 00000000 = the note was
# silent) and the run's end reason (Limit expected).
#
# usage: key_sweep.sh EMU BOARD.toml SNAP WORKDIR KEY_US
#   EMU      target/release/emu-xy
#   BOARD    the board file the snapshot was taken with (target/os-content.toml)
#   SNAP     the snapshot (target/snaps/os-content-3600.snap)
#   WORKDIR  scratch dir; each point uses WORKDIR/<KEY_US>/ and deletes it after
# A sweep: seq -f %.0f 4150000 1000 4750000 | xargs -P 6 -I{} sh key_sweep.sh EMU BOARD SNAP W {}
set -eu
emu=$1 board=$2 snap=$3 work=$4 key=$5
d=$work/$key
mkdir -p "$d"
up=$((key + 200000))
limit=$(((key + 200000 + 1000) * 1000))
sed "s/^limit_ns = .*/limit_ns = $limit/" "$board" > "$d/b.toml"
printf '%dus key 0x21 down\n%dus key 0x21 up\n' "$key" "$up" > "$d/s.txt"
"$emu" run "$d/b.toml" --restore "$snap" --scenario "$d/s.txt" --out "$d/out" > /dev/null 2>&1 || true
r=$d/out/os_report.txt
end=$(awk '/^end /{print $2; exit}' "$r" 2>/dev/null || true)
peak=$(sed -n 's/.*audio frames (peak \([0-9a-f]*\) on slots.*/\1/p' "$r" 2>/dev/null | head -1)
echo "$key peak ${peak:-none} end ${end:-none}"
rm -rf "$d"
