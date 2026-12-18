#!/usr/bin/env python3
"""The hardware register sweep's driver (README.md beside it).

    sweep.py plan  [--core master]          the read pass's probes and blocks, build/plan-<core>.*
    sweep.py build                          assemble and link the read routine, build/sweep.bin
    sweep.py selftest                       run the routine on a small plan in emu-xy's `cost
                                            call` and check every record it writes
    sweep.py emu   --bootloader LDR --testos LDR [--start ram-boot|os] [--out FILE]
                   [--watch-hwerr]          run the read pass in emu-xy through the test OS's
                                            monitor, write the record file
    sweep.py decode DIR [--out FILE]        a finished emulator run's output directory into the
                                            record file (emu does this itself)
    sweep.py compare UNIT EMU [--known F] [--out F]
                                            the differences per device, checked against the
                                            known list; exits 1 on an unlisted or stale entry
    sweep.py check-writes FILE [--core C]   refuse an address list any address of which the
                                            write table does not allow

Nothing here talks to a unit: the unit side is described in the README and is not written yet.
Python 3, standard library only.
"""
import argparse
import hashlib
import json
import os
import re
import shutil
import struct
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
BUILD = os.path.join(HERE, 'build')

VERSION = 1
FORMAT = 1                      # the record file's `# hw-sweep` version
BASE = 0x89F00000               # the test OS monitor's load region (top 1 MiB of its heap)
PLAN_ADDR = 0x89F04000          # the plan, after the routine's code and data
PLAN_MAX = 0xC000
RES_ADDR = 0x89F10000           # the results area
RES_HDR = 32
RES_MAX = (0x89FE0000 - RES_ADDR - RES_HDR) // 16
PLAN_MAGIC = 0x50535748         # "HWSP"
RES_MAGIC = 0x52535748          # "HWSR"
ERR_BASE = 0x80000000
ARG_WATCH, ARG_EMPTY = 1 << 16, 1 << 17
ST_OK, ST_HWERR, ST_EXC, ST_REFUSED, ST_IVHW, ST_BLOCK = 0, 1, 2, 3, 4, 0xFF
RESULT_NAMES = {ST_OK: 'ok', ST_HWERR: 'hwerr', ST_REFUSED: 'refused', ST_IVHW: 'ivhw'}

# The core MMR pages read word by word (L1 data and instruction control with the CPLBs, the
# event controller, the core timer, the branch predictor), and the core area whose first words
# are probed.
CORE_PAGES = [0x1FC00000, 0x1FC01000, 0x1FC02000, 0x1FC03000, 0x1FC0A000]
CORE_PROBE = (0x1FC00000, 0x1FC10000)
# The system MMR area: every 4 KiB page's first word to PAGE_PROBE_END, then one a MiB.
SYS_START, PAGE_PROBE_END, SYS_END = 0x20000000, 0x20400000, 0x30000000
BLOCK_PROBES = 32               # page probes per block

# The monitor's requests (waffle-boot's tools/testos_mon.py, src/testos/readouts.c).
ROUTE, MON_ID = 0x21, 0x7D
MON_PING, MON_READ, MON_LOAD, MON_RUN = 0, 1, 3, 8
LOAD_CHUNK, READ_WORDS = 240, 60
RUN_MS = 2000                   # the monitor's watchdog for one block's run


# --- Tables -------------------------------------------------------------------------------

def read_tsv(path):
    """The rows of a tab-separated table after its header line, `#` lines skipped."""
    rows, head = [], None
    with open(path) as f:
        for line in f:
            line = line.rstrip('\n')
            if not line or line.startswith('#'):
                continue
            cols = line.split('\t')
            if head is None:
                head = cols
                continue
            rows.append(dict(zip(head, cols)))
    return rows


def registers(path=None):
    """[(addr, width bits, instance, name)] of hrm_registers.tsv."""
    rows = read_tsv(path or os.path.join(HERE, 'hrm_registers.tsv'))
    return [(int(r['addr'], 16), int(r['width']), r['instance'], r['name']) for r in rows]


def ranges(path, core):
    """[(start, end, class or rule, row)] of reads.tsv or writes.tsv for `core`."""
    out = []
    for r in read_tsv(path):
        if r['core'] not in ('both', core):
            continue
        out.append((int(r['start'], 16), int(r['end'], 16), r.get('class') or r.get('rule'), r))
    return out


READ_ORDER = ['skip', 'labelled', 'masked', 'live']


def read_class(cls_ranges, addr, nbytes):
    """The class a read of `nbytes` at `addr` takes, and the row: the first of READ_ORDER whose
    range it touches; (None, None) for a plain read."""
    hit = {}
    for s, e, c, r in cls_ranges:
        if addr <= e and addr + nbytes - 1 >= s and c not in hit:
            hit[c] = r
    for c in READ_ORDER:
        if c in hit:
            return c, hit[c]
    return None, None


def write_rule(w_ranges, addr, nbytes=4):
    """('deny', row) when any deny row touches the access; else the narrowest allow row
    covering all of it; else ('deny', None): deny by default."""
    for s, e, rule, r in w_ranges:
        if rule == 'deny' and addr <= e and addr + nbytes - 1 >= s:
            return 'deny', r
    best = None
    for s, e, rule, r in w_ranges:
        if rule.startswith('allow') and s <= addr and addr + nbytes - 1 <= e:
            if best is None or e - s < best[1] - best[0]:
                best = (s, e, rule, r)
    if best:
        return best[2], best[3]
    return 'deny', None


def check_writes(addrs, core, path=None):
    """The addresses of `addrs` ((addr, bytes) pairs) the write table refuses, with why."""
    w = ranges(path or os.path.join(HERE, 'writes.tsv'), core)
    bad = []
    for a, n in addrs:
        rule, row = write_rule(w, a, n)
        if rule == 'deny':
            bad.append((a, n, row['reason'] if row else 'not on the allow list'))
    return bad


# --- The plan -----------------------------------------------------------------------------

def instance_pages(regs):
    """The 4 KiB pages that hold an HRM register."""
    return sorted({a & ~0xFFF for a, _, _, _ in regs})


def page_probes(regs):
    """[(addr, bytes)] of one populated page, word by word: a word that holds HRM registers is
    read at each register's own address and width, any other word as 32 bits."""
    starts = {}
    for a, w, _, _ in regs:
        starts.setdefault(a, w // 8)
    return starts


def probes(core='master', regs=None, reads_path=None):
    """The read pass's probes for `core`, in blocks: [(block name, [(addr, bytes, class,
    row)])]. Class None is a plain read; skip and labelled are listed but not read."""
    regs = regs if regs is not None else registers()
    cls = ranges(reads_path or os.path.join(HERE, 'reads.tsv'), core)
    starts = page_probes(regs)
    pages = instance_pages(regs)
    blocks = []

    def classify(lst):
        out = []
        for a, n in lst:
            c, r = read_class(cls, a, n)
            out.append((a, n, c, r))
        return out

    for page in pages:
        lst = []
        for w in range(page, page + 0x1000, 4):
            inside = sorted((a, n) for a, n in starts.items() if w <= a < w + 4)
            if not inside:
                lst.append((w, 4))
                continue
            for a, n in inside:
                if a + n <= w + 4:
                    lst.append((a, n))
        blocks.append(('page %08x' % page, classify(lst)))
    populated = set(pages)
    sample = [p for p in range(SYS_START, PAGE_PROBE_END, 0x1000) if p not in populated]
    sample += list(range(PAGE_PROBE_END, SYS_END, 0x100000))
    for k in range(0, len(sample), BLOCK_PROBES):
        part = sample[k:k + BLOCK_PROBES]
        blocks.append(('probe %08x' % part[0], classify([(p, 4) for p in part])))
    for page in CORE_PAGES:
        words = [(w, 4) for w in range(page, page + 0x1000, 4)]
        blocks.append(('core %08x' % page, classify(words)))
    cprobe = [p for p in range(*CORE_PROBE, 0x1000) if p not in CORE_PAGES]
    blocks.append(('core probe %08x' % cprobe[0], classify([(p, 4) for p in cprobe])))
    return blocks


def segments(lst):
    """The read probes of a block as segments [(addr, count, bytes, stride)]."""
    out = []
    for a, n, c, _ in lst:
        if c in ('skip', 'labelled'):
            continue
        if out:
            sa, cnt, sn, st = out[-1]
            if sn == n and cnt < 0xFFFF:
                if cnt == 1 and 0 < a - sa < 0x10000:
                    out[-1] = (sa, 2, n, a - sa)
                    continue
                if cnt > 1 and a == sa + st * cnt:
                    out[-1] = (sa, cnt + 1, n, st)
                    continue
        out.append((a, 1, n, n))
    return out


def plan_bytes(blocks):
    """The plan image the routine reads at PLAN_ADDR."""
    table, segs = [], []
    for _, lst in blocks:
        s = segments(lst)
        table.append((len(segs), len(s)))
        segs += s
    out = struct.pack('<4I', PLAN_MAGIC, VERSION, len(table), len(segs))
    out += b''.join(struct.pack('<2I', a, b) for a, b in table)
    out += b''.join(struct.pack('<3I', a, cnt, n | st << 8) for a, cnt, n, st in segs)
    if len(out) > PLAN_MAX:
        sys.exit('the plan is %d bytes, over its %d' % (len(out), PLAN_MAX))
    return out


def plan(core='master'):
    blocks = probes(core)
    os.makedirs(BUILD, exist_ok=True)
    data = plan_bytes(blocks)
    with open(os.path.join(BUILD, 'plan-%s.bin' % core), 'wb') as f:
        f.write(data)
    with open(os.path.join(BUILD, 'plan-%s.json' % core), 'w') as f:
        json.dump([[name, [[a, n, c, r['reason'] if r else None] for a, n, c, r in lst]]
                   for name, lst in blocks], f)
    n = sum(len(lst) for _, lst in blocks)
    read = sum(1 for _, lst in blocks for _, _, c, _ in lst if c not in ('skip', 'labelled'))
    print('build/plan-%s.bin: %d blocks, %d probes (%d read), %d bytes'
          % (core, len(blocks), n, read, len(data)))
    return blocks


# --- The routine --------------------------------------------------------------------------

V_FIELDS = ['ADDED', 'LAST', 'LASTW', 'FOREIGN', 'EVT3', 'SCTL7', 'SEG', 'SEGS', 'PROBES',
            'EXC', 'CAUSE', 'SECOND']
R_FIELDS = ['MAGIC', 'VERSION', 'COUNT', 'BLOCK', 'RUNS', 'RESULT', 'FCTL', 'SCTL7']
P_FIELDS = ['MAGIC', 'VERSION', 'BLOCKS', 'SEGS']


def constants():
    c = {}
    c.update(('V_%s' % k, 4 * i) for i, k in enumerate(V_FIELDS))
    c.update(('R_%s' % k, 4 * i) for i, k in enumerate(R_FIELDS))
    c.update(('P_%s' % k, 4 * i) for i, k in enumerate(P_FIELDS))
    assert 4 * len(R_FIELDS) <= RES_HDR
    c.update(VAR_BYTES=4 * len(V_FIELDS), P_TABLE=4 * len(P_FIELDS), VERSION=VERSION,
             PLAN_ADDR=PLAN_ADDR, PLAN_MAGIC=PLAN_MAGIC, RES_ADDR=RES_ADDR, RES_HDR=RES_HDR,
             RES_MAX=RES_MAX, RES_MAGIC=RES_MAGIC, ERR_BASE=ERR_BASE,
             ST_OK=ST_OK, ST_HWERR=ST_HWERR, ST_EXC=ST_EXC, ST_REFUSED=ST_REFUSED,
             ST_IVHW=ST_IVHW, ST_BLOCK=ST_BLOCK,
             EVT3_ADDR=0x1FC0200C, ILAT_ADDR=0x1FC0210C,
             SEC_FCTL=0x20004010, SEC_SCTL7=0x20004800 + 8 * 7, SEC_SSTAT7=0x20004804 + 8 * 7)
    return c


def deny_table(core='master'):
    """The routine's own never-read list: reads.tsv's skip rows for `core`."""
    rows = [(s, e) for s, e, c, _ in ranges(os.path.join(HERE, 'reads.tsv'), core) if c == 'skip']
    return ['\t.long %d' % len(rows)] + ['\t.long %#x, %#x' % r for r in rows]


def preprocess(text, core='master'):
    """What this assembler lacks: named constants become numbers, `LDA reg, sym` and `LDI reg,
    value` the two half-register loads, `DENY` the never-read table (as the timing suite's
    suite.py does)."""
    c = constants()
    text = text.replace('\tDENY\n', '\n'.join(deny_table(core)) + '\n')
    names = sorted(c, key=len, reverse=True)
    pat = re.compile(r'\b(' + '|'.join(names) + r')\b')
    text = pat.sub(lambda m: str(c[m.group(1)]), text)

    def ld(m):
        ind, reg, val = m.group(1), m.group(3), m.group(4).strip()
        try:
            v = eval(val, {}) & 0xFFFFFFFF
        except Exception:
            return '%s%s.L = %s; %s.H = %s;' % (ind, reg, val, reg, val)
        return '%s%s.L = %#x; %s.H = %#x;' % (ind, reg, v & 0xFFFF, reg, v >> 16)
    return re.sub(r'^(\s*(?:\w+:\s*)?)LD(A|I) (\w+), (.*)$', ld, text, flags=re.M)


def toolchain():
    d = os.environ.get('BFIN_GNU_BIN')
    if not d or not os.path.exists(os.path.join(d, 'bfin-elf-as')):
        sys.exit('no Blackfin toolchain: set BFIN_GNU_BIN to the directory of bfin-elf-as')
    return d


def run(cmd, **kw):
    r = subprocess.run(cmd, **kw)
    if r.returncode != 0:
        sys.exit('failed: ' + ' '.join(cmd))
    return r


def build(core='master'):
    tc = toolchain()
    os.makedirs(BUILD, exist_ok=True)
    with open(os.path.join(HERE, 'sweep.S')) as f:
        src = preprocess(f.read(), core)
    s = os.path.join(BUILD, 'sweep.s')
    with open(s, 'w') as f:
        f.write(src)
    ld = os.path.join(BUILD, 'sweep.ld')
    with open(ld, 'w') as f:
        f.write('OUTPUT_FORMAT("elf32-bfin")\nOUTPUT_ARCH(bfin)\nENTRY(_sweep_entry)\n'
                'SECTIONS\n{\n\t. = %#x;\n\t.text : { *(.text.entry) *(.text) }\n'
                '\t.data : { *(.data) }\n\t_image_end = .;\n}\n' % BASE)
    o, elf, b = (os.path.join(BUILD, 'sweep.' + x) for x in ('o', 'elf', 'bin'))
    run([os.path.join(tc, 'bfin-elf-as'), '-mcpu=bf706', '-o', o, s])
    run([os.path.join(tc, 'bfin-elf-ld'), '-T', ld, '-o', elf, o])
    run([os.path.join(tc, 'bfin-elf-objcopy'), '-O', 'binary', elf, b])
    syms = {}
    for line in subprocess.check_output([os.path.join(tc, 'bfin-elf-nm'), elf],
                                        text=True).splitlines():
        p = line.split()
        if len(p) == 3:
            syms[p[2]] = int(p[0], 16)
    with open(b, 'rb') as f:
        data = f.read()
    info = dict(base=BASE, entry=syms['_sweep_entry'], size=len(data),
                sha=hashlib.sha256(data).hexdigest()[:16], core=core)
    if BASE + len(data) > PLAN_ADDR:
        sys.exit('the routine runs into the plan at %#x' % PLAN_ADDR)
    with open(os.path.join(BUILD, 'sweep.json'), 'w') as f:
        json.dump(info, f, indent=1)
    print('build/sweep.bin: %d bytes, entry %#x, sha256 %s'
          % (len(data), info['entry'], info['sha']))
    return info


# --- Frames -------------------------------------------------------------------------------

def crc8(data):
    """S-06's CRC-8 (waffle-boot's tools/testos_mon.py `crc8`)."""
    crc = 0
    for b in data:
        crc ^= b ^ 0xA5
        for _ in range(8):
            crc = (crc >> 1) ^ 0xB2 if crc & 1 else crc >> 1
    return crc


def cobs_encode(raw):
    out, block = bytearray(), bytearray()
    for b in raw:
        if b == 0:
            out += bytes([len(block) + 1]) + block
            block = bytearray()
        else:
            block.append(b)
            if len(block) == 254:
                out += b'\xff' + block
                block = bytearray()
    return bytes(out + bytes([len(block) + 1]) + block)


def cobs_decode(enc):
    out, i = bytearray(), 0
    while i < len(enc):
        code = enc[i]
        if code == 0 or i + code > len(enc):
            raise ValueError('bad COBS')
        out += enc[i + 1:i + code]
        i += code
        if code != 0xFF and i < len(enc):
            out.append(0)
    return bytes(out)


def frame(payload, seq, ident=MON_ID, route=ROUTE):
    raw = bytes([route, seq & 0xFF, ident, len(payload)]) + payload
    return cobs_encode(raw + bytes([crc8(raw)])) + b'\0'


def unframe(wire):
    """(seq, id, payload) of a frame's bytes without its delimiter, or None if bad."""
    try:
        raw = cobs_decode(wire)
    except ValueError:
        return None
    if len(raw) < 5 or raw[3] != len(raw) - 5 or crc8(raw[:-1]) != raw[-1]:
        return None
    return raw[1], raw[2], raw[4:-1]


def requests(info, plan_data, blocks, watch=False, read_records=None):
    """The read pass's monitor requests in order: [(what, payload)]."""
    reqs = [('ping', bytes([MON_PING]))]
    image = open(os.path.join(BUILD, 'sweep.bin'), 'rb').read()
    for base, data in ((BASE, image), (PLAN_ADDR, plan_data)):
        for off in range(0, len(data), LOAD_CHUNK):
            reqs.append(('load', bytes([MON_LOAD]) + struct.pack('<I', base + off)
                         + data[off:off + LOAD_CHUNK]))
    for i in range(len(blocks)):
        arg = i | (ARG_WATCH if watch else 0) | (ARG_EMPTY if i == 0 else 0)
        reqs.append(('run %d' % i, bytes([MON_RUN])
                     + struct.pack('<III', info['entry'], arg, RUN_MS)))
    n = read_records if read_records is not None else RES_MAX
    words = (RES_HDR + 16 * n) // 4
    for off in range(0, words, READ_WORDS):
        k = min(READ_WORDS, words - off)
        reqs.append(('read', bytes([MON_READ]) + struct.pack('<IB', RES_ADDR + 4 * off, k)))
    return reqs


# --- The emulator side --------------------------------------------------------------------

GAP_NS = {'ping': 50_000_000, 'load': 3_000_000, 'run': 60_000_000, 'read': 3_000_000}


# The ram-boot path, as at the unit (waffle-boot's wiki: Boot-Menu.md, Developer-Host-Link.md):
# a key held at power-on opens the boot menu; 2 Settings, 1 Developer mode on, 8 back, 3 Developer
# menu, 4 Host link without hold; then the host link's HELLO, APPROVE, RAM_OPEN, RAM_DATA,
# RAM_END and RUN 07, which hands over to the image from RAM with no restart and nothing written.
# Keys: the PSoC's numbers (docs/board.md, "Key map"): M1-M4 0x06-0x09, sound key 8 0x15.
HOLD_AT_POWER_ON = '0000000100000000'      # the PSoC's key status: a key held (bench `menus`)
MENU_KEYS = [(8000, 0x07), (8500, 0x06), (9000, 0x15), (9500, 0x08), (10000, 0x09)]
HOSTLINK_ID = 0x7C
HOSTLINK_START_NS = 12_000_000_000
RAM_CHUNK = 224
MONITOR_AFTER_RUN_NS = 10_000_000_000      # from RUN 07 to the first monitor request


def ram_boot(image):
    """The input script's lines that start `image` from RAM through the boot menu, and the time
    its RUN 07 is sent."""
    lines = ['0ms keystatus %s' % HOLD_AT_POWER_ON]
    for ms, k in MENU_KEYS:
        lines += ['%dms key %#x down' % (ms, k), '%dms key %#x up' % (ms + 100, k)]
    t, seq = HOSTLINK_START_NS, 0
    calls = [(bytes([0x00, 1, 3]), 50_000_000),                  # HELLO, client version 3
             (bytes([0x02, 2]), 50_000_000),                     # APPROVE: state 5, no hold
             (bytes([0x21, 3]) + struct.pack('<I', len(image))
              + hashlib.sha256(image).digest(), 20_000_000)]     # RAM_OPEN
    calls += [(bytes([0x22, 4]) + struct.pack('<I', off) + image[off:off + RAM_CHUNK], 1_000_000)
              for off in range(0, len(image), RAM_CHUNK)]        # RAM_DATA
    calls += [(bytes([0x23, 5]), 200_000_000)]                   # RAM_END
    for payload, gap in calls:
        seq += 1
        lines.append('%dns usb cdc send %s' % (t, frame(payload, seq, ident=HOSTLINK_ID).hex()))
        t += gap
    seq += 1
    lines.append('%dns usb cdc send %s' % (t, frame(bytes([0x20, 6, 0x07]), seq,
                                                    ident=HOSTLINK_ID).hex()))     # RUN 07
    return lines, t


def script(reqs, start_ns, pre=()):
    """The input script: `pre`'s lines, then `reqs` from `start_ns`, each frame its own CDC
    transfer."""
    lines = ['# hw-sweep: the read pass through the test OS monitor (tools/hw-sweep/sweep.py)']
    lines += list(pre)
    t = start_ns
    for seq, (what, payload) in enumerate(reqs, 1):
        lines.append('%dns usb cdc send %s' % (t, frame(payload, seq).hex()))
        t += GAP_NS[what.split()[0]]
    return '\n'.join(lines) + '\n', t


def board_file(bootloader, testos, limit_ns, interp=False):
    """The emulator's board: emu-xy's first stage and `bootloader` in the built flash, the test
    OS monitor as the card's OS too (what a normal start would boot), a USB host, the S-06 check
    byte, and the MMR audit that says what served each read."""
    lines = ['# hw-sweep read pass (tools/hw-sweep/sweep.py emu)', '[images]',
             'bootloader = "%s"' % bootloader, '[os]', 'crc = "s06"', 'os = "%s"' % testos,
             'stall_ms = %d' % (limit_ns // 1_000_000 + 1000), '[usb]', 'host = true',
             '[io]', 'mmr_audit = true', '[run]', 'limit_ns = %d' % limit_ns]
    if not interp:
        lines += ['[cpu]', 'tier = "translator"']
    return '\n'.join(lines) + '\n'


def emu_cmd():
    exe = os.environ.get('EMU_XY')
    if exe:
        return [exe]
    return ['cargo', 'run', '-q', '--release', '-p', 'cli', '-j', '6', '--manifest-path',
            os.path.join(ROOT, 'Cargo.toml'), '--']


def sha16(path):
    with open(path, 'rb') as f:
        return hashlib.sha256(f.read()).hexdigest()[:16]


def git_commit():
    try:
        return subprocess.check_output(['git', '-C', ROOT, 'rev-parse', '--short=10', 'HEAD'],
                                       text=True, stderr=subprocess.DEVNULL).strip()
    except (OSError, subprocess.CalledProcessError):
        return 'unknown'


def emu(bootloader, testos, out=None, watch=False, start_ms=None, interp=False, keep=None,
        path='ram-boot'):
    info = build()
    blocks = plan('master')
    with open(os.path.join(BUILD, 'plan-master.bin'), 'rb') as f:
        plan_data = f.read()
    run_dir = keep or os.path.join(BUILD, 'emu-run')
    if os.path.exists(run_dir):
        shutil.rmtree(run_dir)
    os.makedirs(run_dir)
    for src, name in ((bootloader, 'bootloader.ldr'), (testos, 'testos.ldr')):
        shutil.copyfile(src, os.path.join(run_dir, name))
    pre = []
    if path == 'ram-boot':
        with open(testos, 'rb') as f:
            pre, run07 = ram_boot(f.read())
        start = run07 + MONITOR_AFTER_RUN_NS
    else:
        start = EMU_START_MS * 1_000_000
    if start_ms is not None:
        start = int(start_ms * 1_000_000)
    # The script is sent open loop, so it reads a fixed number of records back. A run that
    # wrote more is run again reading them all: the run is deterministic, so the second one
    # writes the same records.
    bound = READ_RECORDS
    while True:
        text, end = script(requests(info, plan_data, blocks, watch, bound), start, pre)
        with open(os.path.join(run_dir, 'script.txt'), 'w') as f:
            f.write(text)
        with open(os.path.join(run_dir, 'board.toml'), 'w') as f:
            f.write(board_file('bootloader.ldr', 'testos.ldr', end + 200_000_000, interp))
        cmd = emu_cmd() + ['run', os.path.join(run_dir, 'board.toml'), '--scenario',
                           os.path.join(run_dir, 'script.txt'), '--out',
                           os.path.join(run_dir, 'out')]
        print('emu-xy: %s, monitor requests from %.3f s to %.3f s guest time'
              % (path, start / 1e9, end / 1e9), flush=True)
        r = subprocess.run(cmd, capture_output=True, text=True)
        if r.returncode != 0:
            sys.stdout.write(r.stdout[-3000:] + r.stderr[-3000:])
            sys.exit('emu-xy failed')
        words, _ = results_from(replies(os.path.join(run_dir, 'out', 'cdc.log')))
        n = words.get(RES_ADDR + 8)
        if n is None or n <= bound:
            break
        print('%d records, more than the %d read: once more' % (n, bound))
        bound = n
    meta = dict(side='emu', core='master', point='p2-monitor', pass_='read',
                probe='%s v%d' % (info['sha'], VERSION),
                chain='first-stage=emu-xy waffle-boot=%s testos=%s start=%s'
                      % (sha16(bootloader), sha16(testos), path),
                emu_xy=git_commit())
    out = out or os.path.join(BUILD, 'emu-master-p2-read.tsv')
    decode(os.path.join(run_dir, 'out'), out, blocks=blocks, meta=meta)
    return out


EMU_START_MS = 11000            # a normal start's monitor answers by then (the bench's test_os_mon)
READ_RECORDS = 4000            # records read back by the first try


def cdc_frames(path):
    """[(ns, 'tx'|'rx', seq, id, payload)] of a run's cdc.log (tx: host to device)."""
    out = []
    buf = {'tx': bytearray(), 'rx': bytearray()}
    with open(path) as f:
        for line in f:
            p = line.split()
            if len(p) != 4 or p[2] != 'cdc':
                continue
            ns, way, data = int(p[0]), p[1], bytes.fromhex(p[3])
            b = buf[way]
            b += data
            while b'\0' in b:
                wire, _, rest = bytes(b).partition(b'\0')
                b[:] = rest
                got = unframe(wire)
                if got:
                    out.append((ns, way, got[0], got[1], got[2]))
    return out


def replies(path):
    """[(request, reply or None)] of cdc.log's monitor frames, in the order sent. The monitor
    answers each request in turn, with a sequence number of its own, so the n-th reply is the
    n-th request's."""
    pairs, nxt = [], 0
    for _, way, _, ident, payload in cdc_frames(path):
        if ident != MON_ID:
            continue
        if way == 'tx':
            pairs.append([payload, None])
        elif nxt < len(pairs):
            pairs[nxt][1] = payload
            nxt += 1
    return [tuple(p) for p in pairs]


def results_from(pairs):
    """The results area's words, from the READ replies, and the RUN return values."""
    words, runs = {}, []
    for req, rep in pairs:
        if req[0] == MON_RUN:
            arg = struct.unpack('<I', req[5:9])[0]
            ok = rep and rep[0] == 0 and len(rep) >= 5
            ret = struct.unpack('<I', rep[1:5])[0] if ok else None
            runs.append((arg & 0xFFFF, ret))
        elif req[0] == MON_READ:
            addr, k = struct.unpack('<IB', req[1:6])
            if not rep or rep[0] != 0 or len(rep) != 1 + 4 * k:
                continue
            for i in range(k):
                words[addr + 4 * i] = struct.unpack('<I', rep[1 + 4 * i:5 + 4 * i])[0]
    return words, runs


def records(words):
    """[(addr, count, aux, status, v1, v2)] from the results area's words."""
    w = lambda a: words.get(a)  # noqa: E731
    if w(RES_ADDR) != RES_MAGIC:
        sys.exit('the results area has no magic: the routine did not run or was not read')
    n = w(RES_ADDR + 8)
    out = []
    for i in range(n):
        a = RES_ADDR + RES_HDR + 16 * i
        vals = [w(a + 4 * k) for k in range(4)]
        if None in vals:
            sys.exit('record %d of %d was not read back: read more of the results area' % (i, n))
        info = vals[1]
        out.append((vals[0], info >> 16, (info >> 8) & 0xFF, info & 0xFF, vals[2], vals[3]))
    return out


def served(out_dir):
    """{addr: (served_by, backing reads)} of the run's mmr_master.tsv (the MMR audit, counted
    over the whole run from the OS's start: the boot chain's accesses and the routine's)."""
    p = os.path.join(out_dir, 'mmr_master.tsv')
    if not os.path.exists(p):
        return {}
    return {int(r['addr'], 16): (r['served_by'], int(r['backing_reads'])) for r in read_tsv(p)}


def emu_class(entry):
    """The emulator's account of a read: `emu=device:<name>` (the model gave the value),
    `emu=storage:<name>` (a claimed address whose reads fell to plain storage), `emu=unmapped`
    (no device claims it: plain storage, or a fault under a strict policy) or `emu=core` (served
    inside the core)."""
    if entry is None:
        return None
    by, backing_reads = entry
    if by == '?':
        return None
    if by == 'core':
        return 'emu=core'
    if by == 'backing':
        return 'emu=unmapped'
    dev = by[len('backing:'):] if by.startswith('backing:') else by
    return ('emu=storage:' if backing_reads else 'emu=device:') + dev


def hexw(v, nbytes):
    return '%0*x' % (2 * nbytes, v & ((1 << (8 * nbytes)) - 1))


def rows_from(blocks, recs):
    """The record file's rows: (addr, bytes, step, result, value, classes)."""
    got = {}
    probes_by_block = []
    for _, lst in blocks:
        probes_by_block.append([(a, n) for a, n, c, _ in lst if c not in ('skip', 'labelled')])
    # Expand the records block by block: a block's records come before its marker.
    pending = []
    bi = 0
    for addr, count, aux, status, v1, v2 in recs:
        if status == ST_BLOCK:
            bi = addr
            pend_iter = iter(pending)
            for a, n in probes_by_block[bi]:
                rec = next(pend_iter, None)
                if rec is None:
                    break
                got[(a, n)] = rec
            pending = []
            continue
        for _ in range(count):
            pending.append((status, aux, v1, v2))
    rows = []
    for _, lst in blocks:
        for a, n, c, _ in lst:
            if c in ('skip', 'labelled'):
                rows.append((a, n, 'r', 'skipped', '-', ['reason=' + c]))
                continue
            rec = got.get((a, n))
            if rec is None:
                rows.append((a, n, 'r', 'hang', '-', []))
                continue
            status, aux, v1, v2 = rec
            cls = []
            if status == ST_EXC:
                res, val = 'exc%02x' % aux, '-'
            else:
                res = RESULT_NAMES.get(status, 'st%02x' % status)
                val = hexw(v1, n) if status in (ST_OK, ST_IVHW) else '-'
                if status in (ST_OK, ST_IVHW) and v1 != v2:
                    cls.append('live')
                    cls.append('second=' + hexw(v2, n))
            if c == 'masked':
                res, val = 'masked', '-'
                cls = [x for x in cls if x == 'live'] + ['reason=masked']
            elif c == 'live':
                cls.append('expect=live')
            rows.append((a, n, 'r', res, val, cls))
    rows.sort(key=lambda r: (r[0], r[1]))
    return rows


HEADER_KEYS = [('side', 'side'), ('core', 'core'), ('point', 'point'), ('pass', 'pass_'),
               ('probe', 'probe'), ('chain', 'chain'), ('unit', 'unit'), ('emu-xy', 'emu_xy')]


def write_records(path, meta, rows):
    lines = ['# hw-sweep %d' % FORMAT]
    for k, m in HEADER_KEYS:
        if meta.get(m):
            lines.append('# %s %s' % (k, meta[m]))
    lines.append('addr\twidth\tstep\tresult\tvalue\tclass')
    for a, n, step, res, val, cls in rows:
        lines.append('%08x\t%d\t%s\t%s\t%s\t%s' % (a, 8 * n, step, res, val, ','.join(cls) or '-'))
    with open(path, 'w') as f:
        f.write('\n'.join(lines) + '\n')


def decode(out_dir, out, blocks=None, meta=None):
    blocks = blocks or probes('master')
    pairs = replies(os.path.join(out_dir, 'cdc.log'))
    unanswered = [p for p in pairs if p[1] is None]
    words, runs = results_from(pairs)
    bad = [(b, r) for b, r in runs if r is None or r >= ERR_BASE]
    recs = records(words)
    rows = rows_from(blocks, recs)
    by = served(out_dir)
    for a, n, step, res, val, cls in rows:
        e = emu_class(by.get(a))
        if e and res not in ('skipped', 'hang'):
            cls.append(e)
    write_records(out, meta or {'side': 'emu', 'core': 'master', 'point': 'p2-monitor',
                                'pass_': 'read'}, rows)
    counts = {}
    for _, _, _, res, _, cls in rows:
        counts[res] = counts.get(res, 0) + 1
    kinds = {}
    for _, _, _, res, _, cls in rows:
        for c in cls:
            if c.startswith('emu='):
                k = c.split(':')[0]
                kinds[k] = kinds.get(k, 0) + 1
    print('%s: %d rows; %s; served by: %s; %d requests unanswered; %d runs failed'
          % (out, len(rows), ', '.join('%s %d' % kv for kv in sorted(counts.items())),
             ', '.join('%s %d' % kv for kv in sorted(kinds.items())), len(unanswered), len(bad)))
    if bad:
        print('failed runs (block, return):', ', '.join('%d %s' % (b, r if r is None else hex(r))
                                                         for b, r in bad[:20]))
    return rows


# --- The routine's own check -------------------------------------------------------------

SELF_T = 0x89F80000             # test words, in the load region above the results


def selftest_plan():
    """A one-block plan over words of known values and the cases the routine must tell apart,
    with what each probe must record: [(addr, bytes, stride, count)] and the expected records."""
    t = SELF_T
    pokes = [(t, 0x11111111), (t + 4, 0x11111111), (t + 8, 0x22222222), (t + 12, 0x33333333),
             (t + 16, 0x44445555), (t + 20, 0x000000AB)]
    segs = [(t, 4, 4, 4),                   # plain words: a run of two, then two singles
            (0x20004002, 1, 4, 4),          # a misaligned MMR word: exception 0x24
            (0x20075004, 1, 4, 4),          # the OTP controller: refused by the routine itself
            (t + 16, 2, 2, 2),              # two halfwords
            (t + 20, 1, 1, 1)]              # a byte
    want = [(t, 2, 0, ST_OK, 0x11111111, 0x11111111),
            (t + 8, 1, 0, ST_OK, 0x22222222, 0x22222222),
            (t + 12, 1, 0, ST_OK, 0x33333333, 0x33333333),
            (0x20004002, 1, 0x24, ST_EXC, 0, 0),
            (0x20075004, 1, 0, ST_REFUSED, 0, 0),
            (t + 16, 1, 0, ST_OK, 0x5555, 0x5555),
            (t + 18, 1, 0, ST_OK, 0x4444, 0x4444),
            (t + 20, 1, 0, ST_OK, 0xAB, 0xAB),
            (0, 9, 0, ST_BLOCK, 0, 0)]
    data = struct.pack('<4I', PLAN_MAGIC, VERSION, 1, len(segs)) + struct.pack('<2I', 0, len(segs))
    data += b''.join(struct.pack('<3I', a, c, n | st << 8) for a, c, n, st in segs)
    return data, pokes, want


def selftest():
    """Run the routine under `emu-xy cost call` (one core, the bootloader's devices, no OS) on
    the self-test plan and check every record. Exits 1 on a difference."""
    info = build()
    data, pokes, want = selftest_plan()
    for off in range(0, len(data), 4):
        pokes.append((PLAN_ADDR + off, struct.unpack('<I', data[off:off + 4])[0]))
    words = (RES_HDR + 16 * (len(want) + 2)) // 4
    cmd = emu_cmd() + ['cost', 'call', os.path.join(BUILD, 'sweep.bin'), '--base', hex(BASE),
                       '--entry', hex(info['entry']), '--arg', hex(ARG_EMPTY),
                       '--sp', '0x89ff0000', '--dump', '%#x:%d' % (RES_ADDR, words)]
    for a, v in pokes:
        cmd += ['--poke', '%#x=%#x' % (a, v)]
    r = subprocess.run(cmd, capture_output=True, text=True)
    text = r.stdout + r.stderr
    if r.returncode != 0:
        print(text[:3000])
        sys.exit('emu-xy: the routine did not return')
    got = {}
    for line in text.splitlines():
        m = re.match(r'\s*([0-9a-fA-F]{8}):\s*([0-9a-fA-F]{8})\s*$', line)
        if m:
            got[int(m.group(1), 16)] = int(m.group(2), 16)
    recs = records(got)
    ok = recs == want
    for i in range(max(len(recs), len(want))):
        g = recs[i] if i < len(recs) else None
        w = want[i] if i < len(want) else None
        print('%s %s' % ('ok  ' if g == w else 'DIFF', g if g == w else '%s, want %s' % (g, w)))
    print('selftest: %s' % ('passed' if ok else 'FAILED'))
    sys.exit(0 if ok else 1)


# --- The comparison -----------------------------------------------------------------------

def read_records(path):
    """({key: value} header, {(addr, width, step): (result, value, [classes])})."""
    hdr, rows = {}, {}
    with open(path) as f:
        for line in f:
            line = line.rstrip('\n')
            if line.startswith('# '):
                k, _, v = line[2:].partition(' ')
                hdr[k] = v
                continue
            if not line or line.startswith('#') or line.startswith('addr\t'):
                continue
            p = line.split('\t')
            cls = [] if p[5] == '-' else p[5].split(',')
            rows[(int(p[0], 16), int(p[1]), p[2])] = (p[3], p[4], cls)
    return hdr, rows


def instance_of(addr, regs=None, _cache={}):
    """The HRM instance whose pages hold `addr`, `core` for the core MMRs, else `-`."""
    if 'pages' not in _cache:
        pages = {}
        for a, _, inst, _ in (regs if regs is not None else registers()):
            pages.setdefault(a & ~0xFFF, set()).add(inst)
        _cache['pages'] = pages
    if 0x1FC00000 <= addr < 0x20000000:
        return 'core'
    insts = _cache['pages'].get(addr & ~0xFFF)
    return '/'.join(sorted(insts)) if insts else '-'


FAULTS = ('hwerr', 'hang', 'ivhw')


def is_fault(res):
    return res in FAULTS or res.startswith('exc')


def chain_of(cls):
    for c in cls:
        if c.startswith('chain='):
            return c[len('chain='):]
    return None


def differences(unit, emu_rows):
    """[(addr, width, step, kind, mask, unit text, emu text)] where the two files differ."""
    out = []
    for key in sorted(set(unit) | set(emu_rows)):
        a, w, step = key
        u, e = unit.get(key), emu_rows.get(key)
        if u is None or e is None:
            out.append((a, w, step, 'missing', 0, fmt_row(u), fmt_row(e)))
            continue
        ur, uv, uc = u
        er, ev, ec = e
        if ur in ('skipped', 'masked', 'refused') or er in ('skipped', 'masked', 'refused'):
            if ur != er:
                out.append((a, w, step, 'coverage', 0, fmt_row(u), fmt_row(e)))
            continue
        if is_fault(ur) or is_fault(er):
            if ur != er:
                out.append((a, w, step, 'fault', 0, fmt_row(u), fmt_row(e)))
            continue
        ul, el = 'live' in uc or 'expect=live' in uc, 'live' in ec or 'expect=live' in ec
        if ul or el:
            if ('live' in uc) != ('live' in ec):
                out.append((a, w, step, 'live', 0, fmt_row(u), fmt_row(e)))
            continue
        if uv != ev:
            mask = int(uv, 16) ^ int(ev, 16)
            ch = chain_of(uc) or chain_of(ec)
            kind = {'untouched': 'reset value', 'written': 'chain value'}.get(ch, 'value')
            out.append((a, w, step, kind, mask, fmt_row(u), fmt_row(e)))
    return out


def fmt_row(r):
    if r is None:
        return '(none)'
    res, val, _ = r
    return val if res == 'ok' else res


def read_known(path):
    """[(addr, width, kind, mask or None, reason, removes)] of a known.tsv."""
    out = []
    if not path or not os.path.exists(path):
        return out
    for r in read_tsv(path):
        m = r['mask']
        out.append((int(r['addr'], 16), int(r['width']), r['kind'],
                    None if m == '*' else int(m, 16), r['reason'], r.get('removes', '')))
    return out


def check_known(diffs, known):
    """(unlisted differences, stale known entries). A known entry covers a difference at its
    address, width and kind whose differing bits are inside its mask (`*`: any); an entry that
    covers none is stale."""
    used = set()
    unlisted = []
    for d in diffs:
        a, w, _, kind, mask, _, _ = d
        hit = None
        for i, (ka, kw, kk, km, _, _) in enumerate(known):
            if ka == a and kw == w and kk == kind and (km is None or mask & ~km == 0):
                hit = i
                break
        if hit is None:
            unlisted.append(d)
        else:
            used.add(hit)
    stale = [k for i, k in enumerate(known) if i not in used]
    return unlisted, stale


def report(unit_path, emu_path, known_path=None):
    """The Markdown report and whether the check passes."""
    uh, ur = read_records(unit_path)
    eh, er = read_records(emu_path)
    diffs = differences(ur, er)
    known = read_known(known_path)
    unlisted, stale = check_known(diffs, known)
    listed = set(map(id, diffs)) - set(map(id, unlisted))
    lines = ['# hw-sweep comparison', '',
             '- unit: %s (%s, %s, %s)' % (os.path.basename(unit_path), uh.get('side', '?'),
                                         uh.get('core', '?'), uh.get('point', '?')),
             '- emu: %s (%s, %s, %s)' % (os.path.basename(emu_path), eh.get('side', '?'),
                                        eh.get('core', '?'), eh.get('point', '?')),
             '- %d rows compared, %d differences: %d listed in the known list, %d not; %d known '
             'entries no longer differ' % (len(set(ur) | set(er)), len(diffs), len(listed),
                                           len(unlisted), len(stale)), '']
    by_dev = {}
    for d in diffs:
        by_dev.setdefault(instance_of(d[0]), []).append(d)
    if by_dev:
        kinds = sorted({d[3] for d in diffs})
        lines += ['| Device | ' + ' | '.join(kinds) + ' |', '|---' * (len(kinds) + 1) + '|']
        for dev in sorted(by_dev):
            cnt = [sum(1 for d in by_dev[dev] if d[3] == k) for k in kinds]
            lines.append('| %s | %s |' % (dev, ' | '.join(str(c) for c in cnt)))
        lines.append('')
    for dev in sorted(by_dev):
        lines += ['## %s' % dev, '', '| Address | Width | Step | Kind | Unit | Emulator | Known |',
                  '|---|---|---|---|---|---|---|']
        for d in by_dev[dev]:
            a, w, step, kind, mask, ut, et = d
            lines.append('| %08x | %d | %s | %s | %s | %s | %s |'
                         % (a, w, step, kind, ut, et, 'no' if d in unlisted else 'yes'))
        lines.append('')
    if stale:
        lines += ['## Known entries that no longer differ', '']
        lines += ['- %08x %d %s: %s' % (a, w, k, reason) for a, w, k, _, reason, _ in stale]
        lines.append('')
    return '\n'.join(lines) + '\n', not unlisted and not stale


# --- Command line -------------------------------------------------------------------------

def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    ap.add_argument('cmd', choices=['plan', 'build', 'selftest', 'emu', 'decode', 'compare',
                                    'check-writes'])
    ap.add_argument('files', nargs='*')
    ap.add_argument('--core', choices=['master', 'slave'], default='master')
    ap.add_argument('--bootloader', help='emu: the bootloader LDR (waffle-boot.ldr)')
    ap.add_argument('--testos', help='emu: the test OS with its monitor (waffle-test-mon.ldr)')
    ap.add_argument('--out')
    ap.add_argument('--known', help='compare: the known differences (known.tsv)')
    ap.add_argument('--watch-hwerr', action='store_true',
                    help='emu: watch the SEC source 7 (the routine writes SCTL7 and SSTAT7)')
    ap.add_argument('--start-ms', type=float, help='emu: guest time of the first request')
    ap.add_argument('--interp', action='store_true',
                    help='emu: the interpreter, not the translator')
    ap.add_argument('--run-dir', help='emu: where the run goes (default build/emu-run)')
    ap.add_argument('--start', choices=['ram-boot', 'os'], default='ram-boot',
                    help='emu: start the test OS from RAM through the boot menu, as at the unit '
                         '(default), or as the card\'s OS')
    a = ap.parse_args()
    if a.cmd == 'plan':
        plan(a.core)
    elif a.cmd == 'build':
        build(a.core)
    elif a.cmd == 'selftest':
        selftest()
    elif a.cmd == 'emu':
        if not a.bootloader or not a.testos:
            sys.exit('emu needs --bootloader and --testos')
        emu(a.bootloader, a.testos, a.out, a.watch_hwerr, a.start_ms, a.interp, a.run_dir,
            a.start)
    elif a.cmd == 'decode':
        decode(a.files[0], a.out or os.path.join(BUILD, 'emu-master-p2-read.tsv'))
    elif a.cmd == 'compare':
        text, ok = report(a.files[0], a.files[1], a.known)
        if a.out:
            with open(a.out, 'w') as f:
                f.write(text)
        else:
            sys.stdout.write(text)
        sys.exit(0 if ok else 1)
    elif a.cmd == 'check-writes':
        addrs = []
        with open(a.files[0]) as f:
            for line in f:
                p = line.split('#', 1)[0].split()
                if p:
                    addrs.append((int(p[0], 16), int(p[1]) // 8 if len(p) > 1 else 4))
        bad = check_writes(addrs, a.core)
        for ad, n, why in bad:
            print('%08x/%d refused: %s' % (ad, 8 * n, why))
        sys.exit(1 if bad else 0)


if __name__ == '__main__':
    main()
