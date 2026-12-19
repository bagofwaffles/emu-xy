#!/usr/bin/env python3
"""The hardware register sweep's driver (README.md beside it).

    sweep.py plan  [--core master]          the read pass's probes and blocks, build/plan-<core>.*
    sweep.py build                          assemble and link the read routine, build/sweep.bin
    sweep.py selftest                       run the routine on a small plan in emu-xy's `cost
                                            call` and check every record it writes
    sweep.py emu   --bootloader LDR --testos LDR [--start ram-boot|os] [--out FILE]
                   [--watch-hwerr] [--no-presets]
                                            run the read pass in emu-xy through the test OS's
                                            monitor, write the record file
    sweep.py decode DIR [--out FILE]        a finished emulator run's output directory into the
                                            record file (emu does this itself)
    sweep.py unit [--port P] [--session DIR] [--out FILE] [--resume | --skip-hung]
                  [--first-block-only [--emu-records FILE]] [--allow-fault-reset] [--dry-run]
                  [--bootloader LDR] [--testos LDR] [--unit-label NAME]
                                            the read pass on a unit through its test OS monitor,
                                            each request waiting for its reply (not yet run on
                                            a unit); --dry-run prints every frame, opens nothing
    sweep.py emu-session --bootloader LDR --testos LDR [--out FILE] [--session DIR]
                                            the same driver against emu-xy, replayed through
                                            its input script (emu-xy has no live serial port)
    sweep.py compare UNIT EMU [--known F] [--out F]
                                            the differences per device, checked against the
                                            known list; exits 1 on an unlisted or stale entry
    sweep.py check-writes FILE [--core C]   refuse an address list any address of which the
                                            write table does not allow
    sweep.py mask FILE --out F              a record file with reads.tsv's masked and skipped
                                            ranges applied (a unit's file before it is committed)
    sweep.py read-faults FIXTURE --out F    the byte ranges whose reads faulted on the unit, for
                                            emu-xy's bus (crates/bus/src/measured/
                                            read_faults.tsv)
    sweep.py reset-values FIXTURE EMU --out F
                                            the HRM reset values the unit read where emu-xy
                                            (a pass with --no-presets) read 0 from storage (crates/bus/src/measured/
                                            reset_values.tsv)

Only `unit` without --dry-run talks to a unit, through waffle-boot's tools/testos_mon.py
(WAFFLE_BOOT_DIR or TESTOS_MON). Python 3, standard library only.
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
# The second routine (passes.S): the fault-status probe and the mask pass.
PLAN2_MAGIC = 0x32535748        # "HWS2"
ST_NOEXC, ST_BUSY, ST_RFAIL, ST_CLEAR, ST_MDATA = 5, 6, 7, 8, 9
ARG_CLEAR, ARG_ARMED = 1 << 18, 1 << 19
MODES = {'fault-status': 1, 'mask': 2}
PASSES = ['read', 'dense', 'fault-status', 'mask']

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


def preprocess(text, core='master', consts=None, tables=None):
    """What this assembler lacks: named constants become numbers, `LDA reg, sym` and `LDI reg,
    value` the two half-register loads, `DENY` the never-read table (as the timing suite's
    suite.py does), and any other table of `tables` ({name: lines}) in place of its name."""
    c = consts or constants()
    text = text.replace('\tDENY\n', '\n'.join(deny_table(core)) + '\n')
    for name, lines in (tables or {}).items():
        text = text.replace('\t%s\n' % name, '\n'.join(lines) + '\n')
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
    """The read pass's routine, build/sweep.bin."""
    with open(os.path.join(HERE, 'sweep.S')) as f:
        src = preprocess(f.read(), core)
    return assemble(src, 'sweep', '_sweep_entry', core)


def assemble(src, stem, entry, core):
    """Assemble and link `src` at BASE into build/<stem>.bin; its build/<stem>.json."""
    tc = toolchain()
    os.makedirs(BUILD, exist_ok=True)
    s = os.path.join(BUILD, stem + '.s')
    with open(s, 'w') as f:
        f.write(src)
    ld = os.path.join(BUILD, stem + '.ld')
    with open(ld, 'w') as f:
        f.write('OUTPUT_FORMAT("elf32-bfin")\nOUTPUT_ARCH(bfin)\nENTRY(%s)\n'
                'SECTIONS\n{\n\t. = %#x;\n\t.text : { *(.text.entry) *(.text) }\n'
                '\t.data : { *(.data) }\n\t_image_end = .;\n}\n' % (entry, BASE))
    o, elf, b = (os.path.join(BUILD, stem + '.' + x) for x in ('o', 'elf', 'bin'))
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
    info = dict(base=BASE, entry=syms[entry], size=len(data),
                sha=hashlib.sha256(data).hexdigest()[:16], core=core)
    if BASE + len(data) > PLAN_ADDR:
        sys.exit('the routine runs into the plan at %#x' % PLAN_ADDR)
    with open(os.path.join(BUILD, stem + '.json'), 'w') as f:
        json.dump(info, f, indent=1)
    print('build/%s.bin: %d bytes, entry %#x, sha256 %s'
          % (stem, len(data), info['entry'], info['sha']))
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


def requests(info, plan_data, blocks, watch=False, read_records=None, image=None, flags=0):
    """A pass's monitor requests in order, open loop: [(what, payload)]. `image` is the routine
    (build/sweep.bin when None); `flags` go into every RUN's argument."""
    reqs = [('ping', bytes([MON_PING]))]
    if image is None:
        image = open(os.path.join(BUILD, 'sweep.bin'), 'rb').read()
    for base, data in ((BASE, image), (PLAN_ADDR, plan_data)):
        for off in range(0, len(data), LOAD_CHUNK):
            reqs.append(('load', bytes([MON_LOAD]) + struct.pack('<I', base + off)
                         + data[off:off + LOAD_CHUNK]))
    for i in range(len(blocks)):
        arg = i | (ARG_WATCH if watch else 0) | (ARG_EMPTY if i == 0 else 0) | flags
        reqs.append(('run %d' % i, bytes([MON_RUN])
                     + struct.pack('<III', info['entry'], arg, RUN_MS)))
    n = read_records if read_records is not None else RES_MAX
    words = (RES_HDR + 16 * n) // 4
    for off in range(0, words, READ_WORDS):
        k = min(READ_WORDS, words - off)
        reqs.append(('read', bytes([MON_READ]) + struct.pack('<IB', RES_ADDR + 4 * off, k)))
    return reqs


# --- The emulator side --------------------------------------------------------------------

GAP_NS = {'ping': 50_000_000, 'load': 3_000_000, 'run': 60_000_000, 'read': 3_000_000,
          'last': 50_000_000}


# The ram-boot path, as at the unit (waffle-boot's wiki: Boot-Menu.md, Developer-Host-Link.md):
# a key held at power-on opens the boot menu; 2 Settings, 1 Developer mode on, 8 back, 3 Developer
# menu, 4 Host link without hold; then the host link's HELLO, APPROVE, RAM_OPEN, RAM_DATA,
# RAM_END and RUN 07, which hands over to the image from RAM with no restart and nothing written.
# The digits are the number keys, sound keys 1 to 8 (the PSoC's 0x0e to 0x15, docs/board.md, "Key
# map"), which choose an item by its digit in every release. M1 to M4 were digits 1 to 4 too up to
# 0.9.59; from 0.9.60 the boot menu's view takes them as its tabs and soft keys (M2 opens Install, M4
# System), so they are not used here. The menu shows by 7 s in 0.9.59 and 0.9.66 alike.
HOLD_AT_POWER_ON = '0000000100000000'      # the PSoC's key status: a key held (bench `menus`)
MENU_DIGITS = [(8000, 2), (8500, 1), (9000, 8), (9500, 3), (10000, 4)]


def digit_key(d):
    """The PSoC's key number of the number key `d` (1 to 8)."""
    return 0x0e + d - 1


MENU_KEYS = [(ms, digit_key(d)) for ms, d in MENU_DIGITS]
HOSTLINK_ID = 0x7C
# hostlink.py's names (waffle-boot's tools/hostlink.py) for the replies' status and session bytes
HL_CALLS = {0x00: 'HELLO', 0x02: 'APPROVE', 0x20: 'RUN', 0x21: 'RAM_OPEN', 0x22: 'RAM_DATA',
            0x23: 'RAM_END'}
HL_STATUS = ['ok', 'host link off', 'not approved: hold 1 on the unit', 'never from a host',
             'malformed', 'not in this build', 'path refused', 'not found', 'exists', 'I/O error',
             'busy', 'checksum mismatch', 'offset', 'volume not answering', 'read only',
             'refused by the unit']
HL_SESSIONS = ['none', 'pending', 'approved', 'refused', 'timed out', 'approved, no hold',
               'trusted']
HL_NO_HOLD = 5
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


def ram_boot_problem(frames):
    """What went wrong on the host link's ram-boot in a run's cdc frames (`cdc_frames`), or None.
    The script sends it open loop, so this reads the bootloader's replies afterwards."""
    sent, got = [], {}
    for _, way, _, ident, p in frames:
        if ident != HOSTLINK_ID or len(p) < 2:
            continue
        if way == 'tx':
            sent.append((p[0], p[1]))
        elif len(p) >= 3:
            got.setdefault((p[0], p[1]), p[2:])
    for call, tag in sent:
        name = HL_CALLS.get(call, '0x%02x' % call)
        r = got.get((call, tag))
        if r is None:
            if call == 0x20:
                continue        # RUN 07 hands over; its reply may go with the port
            if call == 0x00:
                return ('HELLO had no reply: the boot menu\'s USB serial port was not open (is the '
                        'menu shown by then?)')
            return '%s had no reply' % name
        if r[0] != 0:
            return '%s answered status %d (%s)' % (
                name, r[0], HL_STATUS[r[0]] if r[0] < len(HL_STATUS) else 'unknown')
        if call == 0x02 and (len(r) < 2 or r[1] != HL_NO_HOLD):
            s = r[1] if len(r) > 1 else None
            return ('APPROVE answered session %s, not "approved, no hold": the boot menu\'s keys did '
                    'not turn on Developer menu, Host link without hold (ask the run for screenshots, '
                    '[io] screenshots, to see where they went)'
                    % ('"%s"' % HL_SESSIONS[s] if s is not None and s < len(HL_SESSIONS) else s))
    return None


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


# `[os]` lines every emulator board gets (`--no-presets`: `reset_values = false`).
OS_KEYS = []


def board_file(bootloader, testos, limit_ns, interp=False):
    """The emulator's board: emu-xy's first stage and `bootloader` in the built flash, the test
    OS monitor as the card's OS too (what a normal start would boot), a USB host, the S-06 check
    byte, and the MMR audit that says what served each read."""
    lines = ['# hw-sweep read pass (tools/hw-sweep/sweep.py emu)', '[images]',
             'bootloader = "%s"' % bootloader, '[os]', 'crc = "s06"', 'os = "%s"' % testos,
             'stall_ms = %d' % (limit_ns // 1_000_000 + 1000)] + OS_KEYS + ['[usb]', 'host = true',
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


def emu_prepare(bootloader, testos, run_dir, path='ram-boot', start_ms=None):
    """A fresh run directory with the images, and (the input script's lines before the monitor's
    requests, the guest time of the first request)."""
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
    return pre, start


def emu_run(run_dir, reqs, pre, start, interp=False, label=''):
    """Run emu-xy on `reqs` sent open loop from `start`; the run's output directory."""
    text, end = script(reqs, start, pre)
    with open(os.path.join(run_dir, 'script.txt'), 'w') as f:
        f.write(text)
    with open(os.path.join(run_dir, 'board.toml'), 'w') as f:
        f.write(board_file('bootloader.ldr', 'testos.ldr', end + 200_000_000, interp))
    out_dir = os.path.join(run_dir, 'out')
    cmd = emu_cmd() + ['run', os.path.join(run_dir, 'board.toml'), '--scenario',
                       os.path.join(run_dir, 'script.txt'), '--out', out_dir]
    print('emu-xy: %s, %d monitor requests from %.3f s to %.3f s guest time'
          % (label, len(reqs), start / 1e9, end / 1e9), flush=True)
    r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode != 0:
        sys.stdout.write(r.stdout[-3000:] + r.stderr[-3000:])
        sys.exit('emu-xy failed')
    if pre:
        problem = ram_boot_problem(cdc_frames(os.path.join(out_dir, 'cdc.log')))
        if problem:
            sys.exit('the ram-boot did not start the test OS: %s' % problem)
    return out_dir


def emu_meta(info, bootloader, testos, path, spec=None):
    meta = dict(side='emu', core='master', point='p2-monitor', pass_='read',
                probe='%s v%d' % (info['sha'], VERSION),
                chain='first-stage=emu-xy waffle-boot=%s testos=%s start=%s'
                      % (sha16(bootloader), sha16(testos), path),
                emu_xy=git_commit())
    return with_pass(meta, spec)


def with_pass(meta, spec):
    """A pass other than the read pass names itself and its plan in the header."""
    if spec and spec['name'] != 'read':
        meta['pass_'] = spec['name']
        meta['plan'] = '%s %s%s' % (spec['name'], spec['plan_hash'],
                                    ' clear' if spec.get('clear') else '')
    return meta


def emu(bootloader, testos, out=None, watch=False, start_ms=None, interp=False, keep=None,
        path='ram-boot', spec=None):
    """A pass in emu-xy, open loop; the read pass when `spec` is None."""
    if spec is None:
        info = build()
        blocks = plan('master')
        with open(os.path.join(BUILD, 'plan-master.bin'), 'rb') as f:
            plan_data = f.read()
        image, flags, rows, name = None, 0, rows_from, 'read'
    else:
        info, blocks, plan_data = spec['info'], spec['blocks'], spec['plan']
        image, flags, rows, name = spec['image'], spec['flags'], spec['rows'], spec['name']
    run_dir = keep or os.path.join(BUILD, 'emu-run' if name == 'read' else 'emu-run-' + name)
    pre, start = emu_prepare(bootloader, testos, run_dir, path, start_ms)
    # The script is sent open loop, so it reads a fixed number of records back. A run that
    # wrote more is run again reading them all: the run is deterministic, so the second one
    # writes the same records.
    bound = READ_RECORDS
    while True:
        out_dir = emu_run(run_dir, requests(info, plan_data, blocks, watch, bound, image, flags),
                          pre, start, interp, path)
        words, _ = results_from(replies(os.path.join(out_dir, 'cdc.log')))
        n = words.get(RES_ADDR + 8)
        if n is None or n <= bound:
            break
        print('%d records, more than the %d read: once more' % (n, bound))
        bound = n
    out = out or os.path.join(BUILD, 'emu-master-p2-%s.tsv' % name)
    decode(out_dir, out, blocks=blocks, meta=emu_meta(info, bootloader, testos, path, spec),
           rows=rows)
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
    (no device claims it: plain storage, or a fault under a strict policy), `emu=measured` (a
    measured read-only constant, bus::measured) or `emu=core` (served inside the core)."""
    if entry is None:
        return None
    by, backing_reads = entry
    if by == '?':
        return None
    if by == 'core':
        return 'emu=core'
    if by == 'measured':
        return 'emu=measured'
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
               ('probe', 'probe'), ('plan', 'plan'), ('chain', 'chain'), ('unit', 'unit'),
               ('emu-xy', 'emu_xy')]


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


def decode(out_dir, out, blocks=None, meta=None, rows=None):
    blocks = blocks or probes('master')
    pairs = replies(os.path.join(out_dir, 'cdc.log'))
    unanswered = [p for p in pairs if p[1] is None]
    words, runs = results_from(pairs)
    bad = [(b, r) for b, r in runs if r is None or r >= ERR_BASE]
    recs = records(words)
    rows = (rows or rows_from)(blocks, recs)
    add_emu_classes(rows, out_dir)
    write_records(out, meta or {'side': 'emu', 'core': 'master', 'point': 'p2-monitor',
                                'pass_': 'read'}, rows)
    print(summary(out, rows, len(unanswered), len(bad)))
    if bad:
        print('failed runs (block, return):', ', '.join('%d %s' % (b, r if r is None else hex(r))
                                                         for b, r in bad[:20]))
    return rows


def add_emu_classes(rows, out_dir):
    """Each row's `emu=` class from the run's MMR audit (none when it has no audit)."""
    by = served(out_dir)
    for a, n, step, res, val, cls in rows:
        e = emu_class(by.get(a))
        if e and res not in ('skipped', 'hang'):
            cls.append(e)


def summary(out, rows, unanswered, bad):
    """The one-line account of a record file."""
    counts = {}
    for _, _, _, res, _, cls in rows:
        counts[res] = counts.get(res, 0) + 1
    kinds = {}
    for _, _, _, res, _, cls in rows:
        for c in cls:
            if c.startswith('emu='):
                k = c.split(':')[0]
                kinds[k] = kinds.get(k, 0) + 1
    return ('%s: %d rows; %s; served by: %s; %d requests unanswered; %d runs failed'
            % (out, len(rows), ', '.join('%s %d' % kv for kv in sorted(counts.items())),
               ', '.join('%s %d' % kv for kv in sorted(kinds.items())), unanswered, bad))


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


# --- The dense pass -----------------------------------------------------------------------
#
# The read pass probed every page no register is on with one word. Where that word read a value
# on the unit, the dense pass reads every word of the page, one page a block, with the read
# routine (sweep.S, unchanged) and its own plan.

FIXTURE = os.path.join(ROOT, 'crates', 'cli', 'tests', 'hw_sweep', 'unit-master-p2-read.tsv')
# Pages the dense pass reads but whose values it does not write down: beside the crypto engines
# (reads.tsv skips TRNG0, PKA0 and PKIC0 themselves), in no register list. [inference]
DENSE_MASKED = [
    (0x200F1000, 0x200F3FFF, 'dense: between TRNG0 and PKA0, in no register list; beside the '
                             'crypto engines it may hold key material [inference]'),
    (0x200F9000, 0x200FFFFF, 'dense: above PKIC0, in no register list; beside the crypto '
                             'engines it may hold key material [inference]')]


def page_set(lo, hi):
    return set(range(lo & ~0xFFF, (hi & ~0xFFF) + 1, 0x1000))


def dense_pages(core='master', records_path=None, regs=None, reads_path=None):
    """The pages the read pass read at one word only (no register is on them) where a record
    file (the fixture by default) says that word read a value, in the order the dense pass
    reads them: first the pages nearest a page the read pass read whole without a skipped or
    labelled word (known harmless), last those next to a page reads.tsv skips (a read there
    changes something or may expose a secret) or in DENSE_MASKED; by address within each."""
    regs = regs if regs is not None else registers()
    reads_path = reads_path or os.path.join(HERE, 'reads.tsv')
    blocks = probes(core, regs, reads_path)
    _, rows = read_records(records_path or FIXTURE)
    count, word = {}, {}
    for _, lst in blocks:
        for a, n, c, _ in lst:
            p = a & ~0xFFF
            count[p] = count.get(p, 0) + 1
            word[p] = (a, n, c)
    pages = []
    for p, k in count.items():
        a, n, c = word[p]
        if k != 1 or c in ('skip', 'labelled'):
            continue
        r = rows.get((a, 8 * n, 'r'))
        if r and r[0] == 'ok':
            pages.append(p)
    cls = ranges(reads_path, core)
    touched = set()
    for s, e, c, _ in cls:
        if c in ('skip', 'labelled') and s < SYS_END:
            touched |= page_set(s, min(e, SYS_END - 1))
    skipped = set()
    for s, e, c, _ in cls:
        if c == 'skip' and s < SYS_END:
            skipped |= page_set(s, min(e, SYS_END - 1))
    harmless = sorted((set(instance_pages(regs)) | set(CORE_PAGES)) - touched)
    risky = set()
    for p in skipped:
        risky |= {p - 0x1000, p, p + 0x1000}
    for s, e, _ in DENSE_MASKED:
        risky |= page_set(s, e)

    def key(p):
        d = min(abs(p - h) for h in harmless) // 0x1000
        return (p in risky, d, p)
    return sorted(pages, key=key)


def dense_probes(core='master', records_path=None, regs=None, reads_path=None):
    """The dense pass's blocks: one page each, every aligned word, reads.tsv's classes applied
    as in the read pass and DENSE_MASKED's pages masked."""
    reads_path = reads_path or os.path.join(HERE, 'reads.tsv')
    cls = ranges(reads_path, core)
    extra = [(s, e, 'masked', {'reason': why}) for s, e, why in DENSE_MASKED]
    blocks = []
    for p in dense_pages(core, records_path, regs, reads_path):
        lst = []
        for w in range(p, p + 0x1000, 4):
            c, r = read_class(cls, w, 4)
            if c is None or c in ('live',):
                c2, r2 = read_class(extra, w, 4)
                if c2:
                    c, r = c2, r2
            lst.append((w, 4, c, r))
        blocks.append(('dense %08x' % p, lst))
    return blocks


# --- The fault-status probe ----------------------------------------------------------------
#
# What one refused read leaves behind: the status set, one read the unit refuses, the status
# set again, one case a RUN (passes.S, MODE 1). Sources are cited by chapter and table: the
# Blackfin+ Programming Reference (PRM) and the ADSP-BF70x Hardware Reference (HRM).

DSTAT_ADDR, FADDR_ADDR = 0x1FC00008, 0x1FC0000C
STATUS_SET = [
    (0, 'SEQSTAT', 'PRM ch. 4, Table 4-15: EXCAUSE and HWERRCAUSE; a system register, read as '
                   'R = SEQSTAT (address 0 here)'),
    (0x1FC00008, 'L1DM_DSTAT', 'PRM ch. 7, Table 7-26: the data CPLB fault status'),
    (0x1FC0000C, 'L1DM_DCPLB_FAULT_ADDR', 'PRM ch. 7, Table 7-23'),
    (0x1FC01008, 'L1IM_ISTAT', 'PRM ch. 7, Table 7-11 (the L1IM register list)'),
    (0x1FC0100C, 'L1IM_ICPLB_FAULT_ADDR', 'PRM ch. 7, Table 7-15'),
    (0x1FC0210C, 'ILAT', 'PRM ch. 4: bit 5 is IVHW, the hardware error interrupt latched'),
    (0x20004004, 'SEC0_GSTAT', 'HRM ch. 8, Table 8-24: ADRERR (bit 30), ERR, ERRC'),
    (0x20004014, 'SEC0_FSTAT', 'HRM ch. 8, Table 8-22: the fault status'),
    (0x20004018, 'SEC0_FSID', 'HRM ch. 8: the source of the last fault'),
    (0x2000483C, 'SEC0_SSTAT7', 'HRM ch. 8, Table 8-27: source 7, the core\'s hardware error'),
    (0x200017E8, 'TRU0_ERRADDR', 'HRM ch. 9, Table 9-6: the address of the first error'),
    (0x200017EC, 'TRU0_STAT', 'HRM ch. 9, Table 9-10: ADDRERR (bit 1), LWERR (bit 0)'),
    (0x20000004, 'RCU0_STAT', 'HRM ch. 35, Table 35-16: ADDRERR (bit 16)'),
    (0x20002008, 'CGU0_STAT', 'HRM ch. 3, Table 3-16: ADDRERR (bit 16)'),
    (0x20003004, 'DPM0_STAT', 'HRM ch. 7, Table 7-12: ADDRERR (bit 16)'),
    (0x20005004, 'SPU0_STAT', 'HRM ch. 4, Table 4-9: ADDRERR (bit 30)'),
    (0x20006004, 'SMPU0_STAT', 'HRM ch. 5, Table 5-19: ADRERR (bit 16), BERR'),
    (0x20006010, 'SMPU0_BADDR', 'HRM ch. 5, Table 5-5: the bus error\'s address'),
    (0x20006014, 'SMPU0_BDTLS', 'HRM ch. 5, Table 5-6: the bus error\'s details'),
    (0x200C8004, 'SMPU1_STAT', 'HRM ch. 5, Table 5-19'),
    (0x200C8010, 'SMPU1_BADDR', 'HRM ch. 5, Table 5-5'),
    (0x200C8014, 'SMPU1_BDTLS', 'HRM ch. 5, Table 5-6')]
# One case a RUN: (name, the address read, why). Each address but the control's read exception
# 0x2E on the unit in the read pass (the fixture). The order puts the blocks whose own address
# error status the HRM names last, so their status is seen before and after their own case.
STATUS_CASES = [
    ('control', 0x20043068, 'TIMER0_TMR0_PER: a register that reads, for comparison'),
    ('core-hole', 0x1FC02040, 'a hole in the core event controller\'s page'),
    ('l1dm-hole', 0x1FC00018, 'a hole in the L1DM page, beside DSTAT'),
    ('empty-page', 0x20009000, 'a page with no register on it'),
    ('dmc0-cphy-ctl', 0x200C01C0, 'DMC0_CPHY_CTL, the one listed register that faulted'),
    ('timer0-hole', 0x20043044, 'a hole in TIMER0, a block with no address error status'),
    ('cgu0-hole', 0x20002044, 'a hole in CGU0 (CGU0_STAT.ADDRERR)'),
    ('sec0-hole', 0x20004038, 'a hole in SEC0 (SEC0_GSTAT.ADRERR)'),
    ('smpu0-hole', 0x20006224, 'a hole in SMPU0 (SMPU0_STAT.ADRERR)'),
    ('tru0-hole', 0x200011A0, 'a hole in TRU0 (TRU0_STAT.ADDRERR, TRU0_ERRADDR)')]
# Written before each case's first status read only with --clear-status (off by default): the
# address error bits the HRM documents as write-1-to-clear, in blocks whose other bits a 0
# leaves alone. Nothing else is ever written by this pass.
STATUS_CLEAR = [
    (0x200017EC, 0x00000003, 'TRU0_STAT', 'ADDRERR (bit 1) and LWERR (bit 0), write-1-to-clear '
                                          '(HRM Table 9-10); both clear re-arm TRU0_ERRADDR '
                                          '(Table 9-6)'),
    (0x20004004, 0x40000000, 'SEC0_GSTAT', 'ADRERR (bit 30), write-1-to-clear (HRM Table 8-24)')]


def status_plan(clear=False, cases=None, items=None, clears=None):
    """The fault-status probe's blocks (one a case, each entry a record the case writes, in
    order) and its plan image."""
    cases = cases if cases is not None else STATUS_CASES
    items = items if items is not None else [(a, n) for a, n, _ in STATUS_SET]
    clears = clears if clears is not None else STATUS_CLEAR
    data = struct.pack('<5I', PLAN2_MAGIC, VERSION, MODES['fault-status'], len(cases), len(items))
    data += b''.join(struct.pack('<I', a) for a, _ in items)
    data += b''.join(struct.pack('<2I', a, 4) for _, a, _ in cases)
    blocks = []
    for k, (name, a, _) in enumerate(cases):
        lst = []
        if clear:
            lst += [(ca, 4, None, {'step': 'clear', 'name': cn}) for ca, _, cn, _ in clears]
        lst += [(sa, 4, None, {'step': 'before', 'name': sn}) for sa, sn in items]
        lst.append((a, 4, None, {'step': 'read', 'name': name}))
        lst += [(DSTAT_ADDR, 4, None, {'step': 'handler', 'name': 'L1DM_DSTAT'}),
                (FADDR_ADDR, 4, None, {'step': 'handler', 'name': 'L1DM_DCPLB_FAULT_ADDR'})]
        lst += [(sa, 4, None, {'step': 'after', 'name': sn}) for sa, sn in items]
        blocks.append(('case %d %s' % (k, name), lst))
    return blocks, data


def block_records(recs):
    """{block: [its records before its marker]} of a run of records."""
    out, pending = {}, []
    for r in recs:
        if r[3] == ST_BLOCK:
            out[r[0]] = pending
            pending = []
        else:
            pending.append(r)
    return out


def status_rows(blocks, recs):
    """The fault-status record file's rows, in the plan's order. Step `c<case>-<phase>`: clear,
    before, read, handler, after. Results: ok, excNN, noexc (the handler's view when the read did
    not fault), cleared (a write of the clear list), refused, hang."""
    per = block_records(recs)
    rows = []
    for bi, (_, lst) in enumerate(blocks):
        got = per.get(bi)
        for k, (a, n, _, row) in enumerate(lst):
            step = 'c%d-%s' % (bi, row['step'])
            cls = ['name=' + row['name']]
            if got is None or k >= len(got):
                rows.append((a, n, step, 'hang', '-', cls))
                continue
            ra, _, aux, st, v1, v2 = got[k]
            if ra != a:
                cls.append('addr=%08x' % ra)
            if st == ST_EXC:
                res, val = 'exc%02x' % aux, '-'
                if row['step'] == 'read':
                    cls.append('seqstat=%08x' % v2)
            elif st == ST_NOEXC:
                res, val = 'noexc', '-'
            elif st == ST_CLEAR:
                res, val = 'cleared', hexw(v1, n)
            elif st == ST_REFUSED:
                res, val = 'refused', '-'
            else:
                res, val = RESULT_NAMES.get(st, 'st%02x' % st), hexw(v1, n)
            rows.append((a, n, step, res, val, cls))
    return rows


# --- The write-mask pass -------------------------------------------------------------------
#
# For each register of writes.tsv's tier 1 (passes.S, MODE 2): save, all ones, read, zeros,
# read, the saved value, read. Not run on a unit without the owner's go for the tier.

MASK_TIER = '1'
MASK_STEPS = {1: 'save', 2: 'ones write', 3: 'ones read', 4: 'zeros write', 5: 'zeros read',
              6: 'restore write', 7: 'restore read', 8: 'restore read back another value'}
MASK_REFUSED = {1: 'not on the routine\'s allow list', 2: 'the pattern sets a kept-clear bit',
                3: 'on the routine\'s never-read list', 4: 'not 32 bits'}


def mask_registers(core='master', regs=None, writes_path=None, tier=MASK_TIER):
    """[(addr, name, instance, pattern, keep_clear)]: the HRM's 32-bit registers that
    writes.tsv allows in `tier` (deny by default: any deny row wins). The "ones" pattern leaves
    the row's `clear` bits clear (an enable)."""
    regs = regs if regs is not None else registers()
    w = ranges(writes_path or os.path.join(HERE, 'writes.tsv'), core)
    out, seen = [], set()
    for a, width, inst, name in sorted(regs):
        if width != 32 or a in seen:
            continue
        seen.add(a)
        rule, row = write_rule(w, a, 4)
        if rule == 'deny' or row.get('tier') != tier:
            continue
        keep = row.get('clear', '-')
        keep = 0 if keep in ('-', '', None) else int(keep, 16)
        out.append((a, name, inst, 0xFFFFFFFF & ~keep, keep))
    return out


def mask_plan(regs):
    """The mask pass's blocks (one an instance) and plan image from mask_registers' list."""
    groups = []
    for a, name, inst, pat, keep in regs:
        if not groups or groups[-1][0] != inst:
            groups.append((inst, []))
        groups[-1][1].append((a, 4, None, {'name': name, 'pattern': pat, 'keep': keep}))
    data = struct.pack('<5I', PLAN2_MAGIC, VERSION, MODES['mask'], len(groups), len(regs))
    first = 0
    for _, lst in groups:
        data += struct.pack('<2I', first, len(lst))
        first += len(lst)
    for _, lst in groups:
        data += b''.join(struct.pack('<3I', a, 4, r['pattern']) for a, _, _, r in lst)
    if len(data) > PLAN_MAX:
        sys.exit('the plan is %d bytes, over its %d' % (len(data), PLAN_MAX))
    return [('mask %s' % inst, lst) for inst, lst in groups], data


def mask_rows(blocks, recs):
    """The mask pass's record file rows: per register `save`, `ones`, `zeros` and `restore`, the
    value each read back (`pattern=` on the save row is what the ones write wrote). A refused
    register has its save row only (`refused`), as has one whose save faulted; `busy` (a
    kept-clear bit was set) is not written. An exception at a later step is that step's result
    (`at=write` or `at=read`); the steps after it are `skipped` up to the restore, which always
    runs. The restore row says `restore=held` or `restore=FAILED`; `ivhw` on it when ILAT's
    hardware error bit was set after the sequence."""
    per = block_records(recs)
    rows = []
    for bi, (_, lst) in enumerate(blocks):
        got = per.get(bi, [])
        pairs = list(zip(got[0::2], got[1::2]))
        for k, (a, n, _, r) in enumerate(lst):
            pat = 'pattern=%08x' % r['pattern']
            if bi not in per or k >= len(pairs):
                rows.append((a, n, 'save', 'hang', '-', [pat]))
                continue
            (ra, _, aux, st, saved, _), (ones, _, baux, _, zeros, rest) = pairs[k]
            fstep, rstep, ivhw = baux & 7, (baux >> 3) & 0xF, baux >> 7
            if st == ST_REFUSED:
                rows.append((a, n, 'save', 'refused', '-', [pat, 'reason=%s' % MASK_REFUSED.get(
                    aux, aux)]))
                continue
            if fstep == 1:
                rows.append((a, n, 'save', 'exc%02x' % aux, '-', [pat]))
                continue
            rows.append((a, n, 'save', 'ok', hexw(saved, n), [pat] + (['busy'] if st == ST_BUSY
                                                                       else [])))
            if st == ST_BUSY:
                continue
            for step, w_, r_, v in (('ones', 2, 3, ones), ('zeros', 4, 5, zeros)):
                if fstep in (w_, r_):
                    rows.append((a, n, step, 'exc%02x' % aux, '-',
                                 ['at=write' if fstep == w_ else 'at=read']))
                elif fstep and fstep < w_:
                    rows.append((a, n, step, 'skipped', '-', ['reason=after-exception']))
                else:
                    rows.append((a, n, step, 'ok', hexw(v, n), []))
            cls = ['ivhw'] if ivhw else []
            if st == ST_RFAIL and rstep in (6, 7):
                res = 'exc%02x' % aux if not fstep else 'fault'
                rows.append((a, n, 'restore', res, '-', ['restore=FAILED', 'at=%s' % (
                    'write' if rstep == 6 else 'read')] + cls))
            elif st == ST_RFAIL:
                rows.append((a, n, 'restore', 'ok', hexw(rest, n), ['restore=FAILED'] + cls))
            else:
                rows.append((a, n, 'restore', 'ok', hexw(rest, n), ['restore=held'] + cls))
    return rows


def mask_facts(rows):
    """{addr: facts} from a mask pass's rows ({(addr, width, step): (result, value, classes)}):
    the written pattern, the four values and what follows from them. `writable`: bits that read
    back what was written both times; `ones_differ`/`zeros_differ`: bits that read back other
    than written; `stuck1`: read 1 after both writes; `w1c`: set before, 0 after writing 1
    (write-1-to-clear candidates); `w1s`: clear before, 1 after writing 1 and still 1 after
    writing 0 (write-1-to-set candidates); `restored`: the restore read back the saved value."""
    by = {}
    for (a, w, step), v in rows.items():
        by.setdefault((a, w), {})[step] = v
    out = {}
    for (a, w), st in sorted(by.items()):
        save = st.get('save')
        if not save:
            continue
        pat = next((int(c[8:], 16) for c in save[2] if c.startswith('pattern=')), None)
        vals = {}
        for k in ('save', 'ones', 'zeros', 'restore'):
            r = st.get(k)
            vals[k] = int(r[1], 16) if r and r[0] == 'ok' else None
        f = dict(width=w, pattern=pat, result=save[0], **vals)
        rs = st.get('restore')
        f['restored'] = bool(rs and 'restore=held' in rs[2])
        s, o, z = vals['save'], vals['ones'], vals['zeros']
        if None not in (s, o, z, pat):
            m = (1 << w) - 1
            f.update(writable=o & ~z & pat & m, ones_differ=(o ^ pat) & m, zeros_differ=z & m,
                     stuck1=o & z & m, w1c=s & ~o & pat & m, w1s=~s & o & z & pat & m)
        out[a] = f
    return out


def mask_facts_text(path):
    """A table of a mask record file's derived facts."""
    _, rows = read_records(path)
    facts = mask_facts(rows)
    lines = ['%-8s %-8s %-8s %-8s %-8s %-8s %-8s %-8s %-8s %s' % (
        'addr', 'saved', 'pattern', 'ones', 'zeros', 'restore', 'writable', 'w1c?', 'w1s?',
        'restore held')]
    h = lambda v: '-' if v is None else '%08x' % v  # noqa: E731
    for a, f in facts.items():
        lines.append('%08x %-8s %-8s %-8s %-8s %-8s %-8s %-8s %-8s %s' % (
            a, h(f['save']), h(f['pattern']), h(f['ones']), h(f['zeros']), h(f['restore']),
            h(f.get('writable')), h(f.get('w1c')), h(f.get('w1s')),
            'yes' if f['restored'] else 'NO (%s)' % f['result']))
    return '\n'.join(lines) + '\n'


# --- The second routine, and the passes as one description ----------------------------------

V2_FIELDS = ['ADDED', 'EVT3', 'STOP', 'NSTAT', 'STAT', 'TARGET', 'EXC', 'CAUSE', 'HSEQ', 'HDSTAT',
             'HFADDR', 'PROBES', 'SEG', 'SEGS', 'SAVED', 'ONES', 'ZEROS', 'REST', 'FSTEP',
             'RSTEP', 'FCAUSE', 'IVHW', 'FORBID', 'IMASK', 'STATUS']
Q_FIELDS = ['MAGIC', 'VERSION', 'MODE', 'COUNT', 'ITEMS']


def constants2(mode):
    """passes.S's constants: the read routine's results header and codes, its own variables and
    plan header."""
    c = {k: v for k, v in constants().items() if not k.startswith('V_')}
    c.update(('V_%s' % k, 4 * i) for i, k in enumerate(V2_FIELDS))
    c.update(('Q_%s' % k, 4 * i) for i, k in enumerate(Q_FIELDS))
    c.update(VAR2_BYTES=4 * len(V2_FIELDS), Q_TABLE=4 * len(Q_FIELDS), MODE=mode,
             PLAN2_MAGIC=PLAN2_MAGIC, ST_NOEXC=ST_NOEXC, ST_BUSY=ST_BUSY, ST_RFAIL=ST_RFAIL,
             ST_CLEAR=ST_CLEAR, ST_MDATA=ST_MDATA, DSTAT_ADDR=DSTAT_ADDR, FADDR_ADDR=FADDR_ADDR)
    return c


def pass_tables(name, allow=None, clears=None):
    """The tables compiled into the second routine: the clear list (fault-status only) and the
    allow list (mask only); the other is empty."""
    clear = ['\t.long 0']
    allow_t = ['\t.long 0']
    if name == 'fault-status':
        clears = clears if clears is not None else STATUS_CLEAR
        clear = ['\t.long %d' % len(clears)] + ['\t.long %#x, %#x' % (a, v)
                                                 for a, v, _, _ in clears]
    if name == 'mask':
        allow_t = ['\t.long %d' % len(allow)] + ['\t.long %#x, 4, %#x' % (a, keep)
                                                  for a, _, _, _, keep in allow]
    return {'CLEAR': clear, 'ALLOW': allow_t}


def build_pass(name, core='master', allow=None, clears=None):
    """The second routine for `name` (fault-status or mask), build/pass-<name>.bin. The mask
    pass's binary holds `allow` (mask_registers' list), the only addresses it will write."""
    with open(os.path.join(HERE, 'passes.S')) as f:
        src = preprocess(f.read(), core, constants2(MODES[name]),
                         pass_tables(name, allow, clears))
    return assemble(src, 'pass-' + name, '_pass_entry', core)


def pass_spec(name, core='master', records=None, clear=False):
    """Everything a pass needs, built now: {name, info, image, blocks, plan, rows, flags,
    plan_hash, allow}. `read` is the read pass as `built()` makes it; `dense` the read routine
    with the dense plan (`records`: the record file whose single probes choose the pages, the
    fixture by default); `fault-status` and `mask` the second routine with their plans."""
    allow = None
    if name == 'read':
        info, image, blocks, plan_data = built()
        rows = rows_from
    else:
        if name == 'dense':
            info = build(core)
            blocks = dense_probes(core, records)
            plan_data = plan_bytes(blocks)
            rows = rows_from
        elif name == 'fault-status':
            info = build_pass(name, core)
            blocks, plan_data = status_plan(clear)
            rows = status_rows
        elif name == 'mask':
            allow = mask_registers(core)
            info = build_pass(name, core, allow=allow)
            blocks, plan_data = mask_plan(allow)
            rows = mask_rows
        else:
            sys.exit('no pass %s' % name)
        with open(os.path.join(BUILD, info_stem(name) + '.bin'), 'rb') as f:
            image = f.read()
        stem = os.path.join(BUILD, 'plan-%s-%s' % (core, name))
        with open(stem + '.bin', 'wb') as f:
            f.write(plan_data)
        with open(stem + '.json', 'w') as f:
            json.dump([[n, [[a, k, c, (r or {}).get('reason') or (r or {}).get('name')]
                            for a, k, c, r in lst]] for n, lst in blocks], f)
        print('build/plan-%s-%s.bin: %d blocks, %d entries, %d bytes'
              % (core, name, len(blocks), sum(len(lst) for _, lst in blocks), len(plan_data)))
    flags = (ARG_CLEAR if name == 'fault-status' and clear else 0) | \
            (ARG_ARMED if name == 'mask' else 0)
    return dict(name=name, info=info, image=image, blocks=blocks, plan=plan_data, rows=rows,
                flags=flags, plan_hash=hashlib.sha256(plan_data).hexdigest()[:16], allow=allow,
                clear=clear)


def info_stem(name):
    return 'sweep' if name in ('read', 'dense') else 'pass-' + name


def cost_run(stem, info, arg, plan_data, pokes, nrec, dumps=()):
    """Run build/<stem>.bin under `emu-xy cost call` with the plan at PLAN_ADDR and `pokes`;
    {addr: word} of the results area's header and `nrec` records, and of `dumps` ((addr,
    words))."""
    pokes = list(pokes)
    for off in range(0, len(plan_data), 4):
        pokes.append((PLAN_ADDR + off, struct.unpack('<I', plan_data[off:off + 4])[0]))
    words = (RES_HDR + 16 * nrec) // 4
    cmd = emu_cmd() + ['cost', 'call', os.path.join(BUILD, stem + '.bin'), '--base', hex(BASE),
                       '--entry', hex(info['entry']), '--arg', hex(arg),
                       '--sp', '0x89ff0000', '--dump', '%#x:%d' % (RES_ADDR, words)]
    for a, n in dumps:
        cmd += ['--dump', '%#x:%d' % (a, n)]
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
    return got


def check_records(label, recs, want):
    """Print each record against what it must be (None in `want` matches any word); True when
    all match."""
    ok = len(recs) == len(want)
    for i in range(max(len(recs), len(want))):
        g = recs[i] if i < len(recs) else None
        w = want[i] if i < len(want) else None
        same = g is not None and w is not None and all(
            b is None or a == b for a, b in zip(g, w))
        ok = ok and same
        print('%s %s %s' % (label, 'ok  ' if same else 'DIFF', g if same else
                            '%s, want %s' % (g, w)))
    return ok


def selftest_status():
    """The fault-status routine under `emu-xy cost call`: a case whose read raises (a misaligned
    MMR word, exception 0x24) and a case whose read does not, the second with the clear list;
    every record checked."""
    info = build_pass('fault-status')
    t = SELF_T
    items = [(0, 'SEQSTAT'), (t, 'T0'), (t + 4, 'T1')]
    cases = [('misaligned', 0x20004002, ''), ('plain', t + 8, '')]
    _, data = status_plan(False, cases, items)
    pokes = [(t, 0x11111111), (t + 4, 0x22222222), (t + 8, 0x33333333)]
    stat = [(0, 1, 0, ST_OK, None, 0), (t, 1, 0, ST_OK, 0x11111111, 0),
            (t + 4, 1, 0, ST_OK, 0x22222222, 0)]
    ok = True
    got = cost_run('pass-fault-status', info, ARG_EMPTY, data, pokes, 12)
    recs = records(got)
    want = stat + [(0x20004002, 1, 0x24, ST_EXC, 0, None), (DSTAT_ADDR, 1, 0, ST_OK, None, 0),
                   (FADDR_ADDR, 1, 0, ST_OK, None, 0)] + stat + [(0, 9, 0, ST_BLOCK, 0, 0)]
    ok &= check_records('case 0', recs, want)
    seq = recs[3][5] if len(recs) > 3 else 0
    print('case 0: the handler\'s SEQSTAT %08x, EXCAUSE %02x' % (seq, seq & 0x3F))
    ok &= seq & 0x3F == 0x24
    got = cost_run('pass-fault-status', info, ARG_EMPTY | ARG_CLEAR | 1, data, pokes, 14)
    recs = records(got)
    want = [(a, 1, 0, ST_CLEAR, v, 0) for a, v, _, _ in STATUS_CLEAR] + stat + [
        (t + 8, 1, 0, ST_OK, 0x33333333, 0), (DSTAT_ADDR, 1, 0, ST_NOEXC, 0, 0),
        (FADDR_ADDR, 1, 0, ST_NOEXC, 0, 0)] + stat + [(1, 11, 0, ST_BLOCK, 0, 0)]
    ok &= check_records('case 1', recs, want)
    return ok


def selftest_mask():
    """The mask routine under `emu-xy cost call`, built with the real allow list: unarmed it
    writes nothing; armed it refuses a RAM word and SEC0_FCTL (not on its list) and a pattern
    that sets DMA0_CFG's enable bit, and does the sequence on DMA0_ADDRSTART and DMA0_CFG,
    restored and checked. The RAM word is read after both runs: unchanged."""
    allow = mask_registers()
    info = build_pass('mask', allow=allow)
    t = SELF_T
    regs = [(t, 'RAM', 'T', 0xFFFFFFFF, 0), (0x20004010, 'SEC0_FCTL', 'T', 0xFFFFFFFF, 0),
            (0x2007C004, 'DMA0_ADDRSTART', 'T', 0xFFFFFFFF, 0),
            (0x2007C008, 'DMA0_CFG', 'T', 0xFFFFFFFF, 0),
            (0x2007C008, 'DMA0_CFG', 'T', 0xFFFFFFFE, 1)]
    _, data = mask_plan(regs)
    pokes = [(t, 0x5A5A5A5A)]
    ok = True
    got = cost_run('pass-mask', info, ARG_EMPTY, data, pokes, 2, [(t, 1)])
    print('unarmed: returned %08x, %d records, the RAM word %08x' % (
        got.get(RES_ADDR + 20, 0), got.get(RES_ADDR + 8, -1), got.get(t, 0)))
    ok &= got.get(RES_ADDR + 20) == ERR_BASE + 7 and got.get(RES_ADDR + 8) == 0
    ok &= got.get(t) == 0x5A5A5A5A
    got = cost_run('pass-mask', info, ARG_EMPTY | ARG_ARMED, data, pokes, 12, [(t, 1)])
    recs = records(got)
    nil = (None, 0, 0, ST_MDATA, None, None)
    want = [(t, 1, 1, ST_REFUSED, 0, 0xFFFFFFFF), (0, 0, 0, ST_MDATA, 0, 0),
            (0x20004010, 1, 1, ST_REFUSED, 0, 0xFFFFFFFF), (0, 0, 0, ST_MDATA, 0, 0),
            (0x2007C004, 1, 0, ST_OK, None, 0xFFFFFFFF), nil,
            (0x2007C008, 1, 2, ST_REFUSED, 0, 0xFFFFFFFF), (0, 0, 0, ST_MDATA, 0, 0),
            (0x2007C008, 1, 0, ST_OK, None, 0xFFFFFFFE), nil,
            (0, 5, 0, ST_BLOCK, 0, 0)]
    ok &= check_records('armed', recs, want)
    for k in (4, 8):
        if len(recs) > k + 1:
            ok &= recs[k + 1][5] == recs[k][4]          # the restore read back the saved value
            print('%08x: saved %08x ones %08x zeros %08x restore %08x' % (
                recs[k][0], recs[k][4], recs[k + 1][0], recs[k + 1][4], recs[k + 1][5]))
    print('armed: the RAM word %08x' % got.get(t, 0))
    ok &= got.get(t) == 0x5A5A5A5A
    return ok


def pass_lines(spec):
    """What a pass will do, in words, printed before a session opens anything."""
    name = spec['name']
    out = ['pass %s: routine %s (sha256 %s), plan %s, %d RUNs' % (
        name, info_stem(name) + '.bin', spec['info']['sha'], spec['plan_hash'],
        len(spec['blocks']))]
    if name == 'dense':
        out.append('pages, in the order read: ' + ' '.join(
            b[0].split()[1] for b in spec['blocks']))
    elif name == 'fault-status':
        out.append('status set (read before and after each case): ' + ', '.join(
            '%s %08x' % (n, a) if a else n for a, n, _ in STATUS_SET))
        for k, (n, a, why) in enumerate(STATUS_CASES):
            out.append('case %d %-14s %08x  %s' % (k, n, a, why))
        if spec['clear']:
            out.append('--clear-status: before each case the routine WRITES:')
            out += ['  %08x <- %08x  %s: %s' % (a, v, n, why) for a, v, n, why in STATUS_CLEAR]
        else:
            out.append('no register is written (the status clear is off; --clear-status would '
                       'write: %s)' % ', '.join('%s %08x <- %08x' % (n, a, v)
                                                for a, v, n, _ in STATUS_CLEAR))
    elif name == 'mask':
        out.append('the routine WRITES each of these %d registers (all ones but the kept-clear '
                   'bits, then 0, then the saved value), and refuses any other address:'
                   % len(spec['allow']))
        out += ['  %08x %-24s %-7s ones %08x%s' % (a, n, i, p, ' (keeps %08x clear)' % k if k
                                                    else '')
                for a, n, i, p, k in spec['allow']]
    return out


# --- The comparison -----------------------------------------------------------------------

def row_addrs(text, width):
    """The addresses of a record row's `addr`: one (`a`), or a run (`a-b`, 32-bit rows only:
    every word from a to b, both included, as written by `compact_lines`)."""
    lo, _, hi = text.partition('-')
    lo = int(lo, 16)
    if not hi:
        return [lo]
    hi = int(hi, 16)
    if width != 32 or lo % 4 or hi % 4 or hi <= lo:
        raise ValueError('record row: bad run %r (32-bit words only)' % text)
    return list(range(lo, hi + 4, 4))


def read_records(path):
    """({key: value} header, {(addr, width, step): (result, value, [classes])}). A run row
    (`a-b`) stands for one row per word, each with the run's step, result, value and class."""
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
            w = int(p[1])
            for a in row_addrs(p[0], w):
                key = (a, w, p[2])
                if key in rows:
                    raise ValueError('%s: a second row for %08x/%d %s' % (path, a, w, p[2]))
                rows[key] = (p[3], p[4], list(cls))
    return hdr, rows


def compact_lines(rows):
    """Record rows (lists of the six text fields, in address order) with each run of two or
    more consecutive 32-bit words that agree in step, result, value and class written as one
    `a-b` row. `read_records` reads it back to the same rows: nothing is dropped."""
    out = []
    for p in rows:
        if out and p[1] == '32' and out[-1][1] == '32' and out[-1][2:] == p[2:]:
            last = out[-1][0]
            end = int(last.partition('-')[2] or last, 16)
            if int(p[0], 16) == end + 4:
                out[-1][0] = '%s-%s' % (last.partition('-')[0], p[0])
                continue
        out.append(list(p))
    return out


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


def known_addrs(text):
    """(first, last, stride) of a known.tsv `addr`: `a`, `a-b` (every word from a to b) or
    `a-b/s` (a, a+s, ... up to b), hex."""
    span, _, step = text.partition('/')
    lo, _, hi = span.partition('-')
    lo = int(lo, 16)
    hi = int(hi, 16) if hi else lo
    step = int(step, 16) if step else 4
    if hi < lo or step <= 0 or (hi - lo) % step:
        raise ValueError('known.tsv: bad address range %r' % text)
    return lo, hi, step


def known_covers(addrs, a):
    lo, hi, step = addrs
    return lo <= a <= hi and (a - lo) % step == 0


def known_name(addrs):
    lo, hi, step = addrs
    if lo == hi:
        return '%08x' % lo
    return '%08x-%08x' % (lo, hi) + ('' if step == 4 else '/%x' % step)


def read_known(path):
    """[((first, last, stride), width, kind, mask or None, reason, removes)] of a known.tsv. An
    entry's addresses are one (`a`) or a range (`a-b`, every word; `a-b/s`, every s bytes)."""
    out = []
    if not path or not os.path.exists(path):
        return out
    for r in read_tsv(path):
        m = r['mask']
        out.append((known_addrs(r['addr']), int(r['width']), r['kind'],
                    None if m == '*' else int(m, 16), r['reason'], r.get('removes', '')))
    return out


def check_known(diffs, known):
    """(unlisted differences, stale known entries). A known entry covers a difference at one of
    its addresses, its width and kind whose differing bits are inside its mask (`*`: any); an
    entry that covers none is stale (a range entry is stale only when it covers none at all)."""
    used = set()
    unlisted = []
    for d in diffs:
        a, w, _, kind, mask, _, _ = d
        hit = None
        for i, (ka, kw, kk, km, _, _) in enumerate(known):
            if known_covers(ka, a) and kw == w and kk == kind and (km is None or mask & ~km == 0):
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
    up, ep = uh.get('pass', 'read'), eh.get('pass', 'read')
    if up != ep:
        sys.exit('compare: %s is a %s pass, %s a %s pass' % (unit_path, up, emu_path, ep))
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
    if uh.get('plan') != eh.get('plan'):
        lines[-1:-1] = ['- the plans differ: unit %s, emu %s' % (uh.get('plan', '(read)'),
                                                                  eh.get('plan', '(read)'))]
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
        lines += ['- %s %d %s: %s' % (known_name(a), w, k, reason)
                  for a, w, k, _, reason, _ in stale]
        lines.append('')
    if up == 'mask':
        for side, path in (('unit', unit_path), ('emu', emu_path)):
            lines += ['## Mask facts, %s' % side, '', '```'] + \
                mask_facts_text(path).rstrip('\n').split('\n') + ['```', '']
    return '\n'.join(lines) + '\n', not unlisted and not stale


# --- Fixtures -----------------------------------------------------------------------------

def mask_records(src, dst, reads_path=None, compact=False):
    """Write `src` (a record file) to `dst` with reads.tsv's classes applied as a pass would
    apply them today: a row a `masked` range touches loses its value (`masked`, with `live` kept
    when the two reads differed), one a `skip` or `labelled` range touches becomes `skipped`.
    For a unit's file whose values must not be committed, and for re-masking a file recorded
    before a range was added. With `compact`, runs of equal 32-bit rows are written as one
    `a-b` row (`compact_lines`). Returns the number of rows changed."""
    hdr_lines, rows = [], []
    core = 'master'
    with open(src) as f:
        for line in f:
            line = line.rstrip('\n')
            if line.startswith('#') or line.startswith('addr\t') or not line:
                if line.startswith('# core '):
                    core = line.split()[2]
                if line and not line.startswith('# masked '):
                    hdr_lines.append(line)
                continue
            p = line.split('\t')
            for a in row_addrs(p[0], int(p[1])):
                rows.append(['%08x' % a] + p[1:])
    cls_ranges = ranges(reads_path or os.path.join(HERE, 'reads.tsv'), core)
    changed = 0
    for p in rows:
        a, n = int(p[0], 16), int(p[1]) // 8
        c, _ = read_class(cls_ranges, a, n)
        cls = [] if p[5] == '-' else p[5].split(',')
        if c == 'masked' and p[3] not in ('masked', 'skipped'):
            p[3], p[4] = 'masked', '-'
            p[5] = ','.join([x for x in cls if x == 'live'] + ['reason=masked'])
            changed += 1
        elif c in ('skip', 'labelled') and p[3] != 'skipped':
            p[3], p[4], p[5] = 'skipped', '-', 'reason=' + c
            changed += 1
    head = [h for h in hdr_lines if not h.startswith('addr\t')]
    with open(reads_path or os.path.join(HERE, 'reads.tsv'), 'rb') as f:
        head.append('# masked reads.tsv %s' % hashlib.sha256(f.read()).hexdigest()[:16])
    if compact:
        rows = compact_lines(rows)
    with open(dst, 'w') as f:
        f.write('\n'.join(head + ['addr\twidth\tstep\tresult\tvalue\tclass']
                          + ['\t'.join(p) for p in rows]) + '\n')
    return changed


READ_FAULT = 'exc2e'            # what the unit's master answered a read of a hole with


def read_fault_ranges(records_paths, regs=None):
    """The byte ranges [(start, end)] (both ends included) whose reads the unit's record files
    say fault with exception 0x2E: each faulting word of a page read word by word, and the
    whole 4 KiB page of a page read at one word only (a page no HRM register is on). Rows
    skipped or masked are not faults; neither is anything outside the pages the passes read.
    `records_paths`: one file or several (the read pass and the dense pass, which reads whole
    the pages the read pass read at one word); a word two files hold must agree."""
    if isinstance(records_paths, str):
        records_paths = [records_paths]
    rows = {}
    for path in records_paths:
        _, more = read_records(path)
        for (a, w, _), r in more.items():
            old = rows.get((a, w))
            if old is not None and is_fault(old[0]) != is_fault(r[0]):
                sys.exit('%08x: %s in one record file and %s in another' % (a, old[0], r[0]))
            rows[(a, w)] = r
    regs = regs if regs is not None else registers()
    populated = set(instance_pages(regs))
    per_page = {}
    for (a, _) in rows:
        per_page[a & ~0xFFF] = per_page.get(a & ~0xFFF, 0) + 1
    spans = []
    for (a, w), (res, _, _) in sorted(rows.items()):
        if not is_fault(res):
            continue
        if res != READ_FAULT:
            sys.exit('%08x: %s, not the %s this table holds' % (a, res, READ_FAULT))
        page = a & ~0xFFF
        if per_page[page] == 1 and page not in populated:
            s, e = page, page + 0xFFF
        else:
            s, e = a & ~3, (a & ~3) + 3
        if spans and spans[-1][1] + 1 >= s:
            spans[-1][1] = max(spans[-1][1], e)
        else:
            spans.append([s, e])
    return [tuple(x) for x in spans]


def reset_values(unit_path, emu_path, reg_path=None):
    """[(addr, bits, value, name)]: the registers whose value on the unit is the HRM's reset value
    (hrm_registers.tsv's `reset`) and not 0, where emu-xy read 0 from plain storage
    (`emu=unmapped` or `emu=storage:...`: no device model gives the register a value) after the
    same boot chain. Rows that move (`live`, `expect=live`) are left out. Both sides agreeing on
    a value the manual gives, against an emulator that never wrote the register, is the evidence
    that the register comes out of reset with it and nobody wrote it. EMU must come from a pass
    without the presets (`sweep.py emu --no-presets`), or every preset would read as written."""
    rows = read_tsv(reg_path or os.path.join(HERE, 'hrm_registers.tsv'))
    hrm = {}
    for r in rows:
        if r.get('reset', '-') != '-':
            hrm[(int(r['addr'], 16), int(r['width']))] = (int(r['reset'], 16), r['name'])
    _, unit = read_records(unit_path)
    _, emu_rows = read_records(emu_path)
    out = []
    for (a, w, step), (ur, uv, uc) in sorted(unit.items()):
        reg = hrm.get((a, w))
        e = emu_rows.get((a, w, step))
        if reg is None or e is None or ur != 'ok' or e[0] != 'ok':
            continue
        er, ev, ec = e
        if any(c in ('live', 'expect=live') for c in uc + ec):
            continue
        if not any(c == 'emu=unmapped' or c.startswith('emu=storage:') for c in ec):
            continue
        u = int(uv, 16)
        if u == reg[0] and u != 0 and int(ev, 16) == 0:
            out.append((a, w, u, reg[1]))
    return out


def write_reset_values(unit_path, emu_path, out):
    hdr, _ = read_records(unit_path)
    vals = reset_values(unit_path, emu_path)
    lines = ['# Reset values of the master\'s registers no device model gives a value: generated by',
             '# tools/hw-sweep/sweep.py reset-values from the read pass fixture, the emulator\'s',
             '# record file and hrm_registers.tsv; do not edit (docs/devices/measured.md).',
             '# Each is the HRM\'s reset value and what the unit read where the emulator read',
             '# plain storage (%s, %s; %s).'
             % (hdr.get('core', '?'), hdr.get('point', '?'), hdr.get('chain', '?')),
             'addr\twidth\tvalue\tname']
    lines += ['%08x\t%d\t%08x\t%s' % v for v in vals]
    with open(out, 'w') as f:
        f.write('\n'.join(lines) + '\n')
    return vals


def write_read_faults(records_paths, out):
    if isinstance(records_paths, str):
        records_paths = [records_paths]
    spans = read_fault_ranges(records_paths)
    passes = ' and '.join(read_records(p)[0].get('pass', 'read') for p in records_paths)
    lines = ['# The master core\'s reads that fault on a unit: generated by tools/hw-sweep/sweep.py',
             '# read-faults from the %s pass fixture%s; do not edit (docs/devices/measured.md).'
             % (passes, 's' if len(records_paths) > 1 else '')]
    for p in records_paths:
        hdr, _ = read_records(p)
        lines.append('# Measured (%s pass): %s, %s, %s; %s'
                     % (hdr.get('pass', 'read'), hdr.get('side', '?'), hdr.get('core', '?'),
                        hdr.get('point', '?'), hdr.get('chain', '?')))
    lines += ['# Byte ranges, both ends included: a read of any width touching one raises %s.'
              % READ_FAULT, 'start\tend']
    lines += ['%08x\t%08x' % s for s in spans]
    with open(out, 'w') as f:
        f.write('\n'.join(lines) + '\n')
    return spans


# --- The session: request and reply -------------------------------------------------------
#
# One driver (Session) does the whole read pass by sending a monitor request and waiting for its
# reply, over any link with `call(payload, timeout) -> reply payload`:
#   UnitLink    a unit's serial port, through waffle-boot's tools/testos_mon.py (WAFFLE_BOOT_DIR
#               or TESTOS_MON); written, never run against a unit yet
#   ReplayLink  a finished emu-xy run's cdc.log: each request must be the one the run sent at
#               that place, and its reply is the run's (emu-xy has no live serial channel)
#   ChannelLink frames over an in-process byte channel: FakeMonitor, for the tests and --dry-run

MON_LAST = 9
MON_MAGIC = 0x4D4F4E31          # PING's answer, "MON1"
MON_NAMES = {MON_PING: 'PING', MON_READ: 'READ', MON_LOAD: 'LOAD', MON_RUN: 'RUN',
             MON_LAST: 'LAST'}  # the only requests a session sends: no WRITE, CALL or BUS
MON_STATUS = {0: 'ok', 1: 'refused', 2: 'bad request', 3: 'the slave is not answering'}
LOAD_END = 0x8A000000           # the load region's end (OPXY_TESTOS_LOAD_END)
SEC_FCTL, SEC_SCTL7 = 0x20004010, 0x20004800 + 8 * 7
FCTL_EN, FCTL_SREN, SCTL_FEN = 1 << 0, 1 << 6, 1 << 1
REPLY_S = 3.0                   # the wait for any reply but RUN's
RUN_SLACK_S = 3.0               # RUN's: its watchdog's time and this (testos_mon.py's `run`)
REPLY_ROUTE = 0x12              # the monitor's replies: the route swapped
ROUTINE_ERRORS = {
    1: "the plan's magic or version is wrong: the plan was not loaded",
    2: 'the plan has no such block',
    3: "the SEC's fault path would reset the chip on a bus error (FCTL.EN, FCTL.SREN and "
       "SCTL7.FEN): the routine refuses to run",
    4: 'the results area is full',
    5: "the block's marker did not fit in the results area",
    6: 'a restore failed (the mask pass)',
    7: 'the mask pass\'s run was not armed: the routine wrote nothing',
    8: 'the plan is for the other routine'}
SESSION_FORMAT = 1
ATTEMPTS = 3                    # tries of a request that is safe to send again (Session.req)
DRAIN_QUIET_S = 0.3             # before a retry: the port quiet this long, at most DRAIN_LIMIT_S
DRAIN_LIMIT_S = 3.0
PING_REPLY = b'\0' + struct.pack('<I', MON_MAGIC)
NOT_READ_BACK = 'its records were not read back'


class LinkError(Exception):
    """A request got no usable reply."""


class NoReply(LinkError):
    pass


class BadFrame(LinkError):
    pass


class Mismatch(LinkError):
    """Replay: the driver sent what the emulator run did not send at that place."""


class Stop(Exception):
    """The session stops here; the text says why and what to do."""

    def __init__(self, text, code=1):
        super().__init__(text)
        self.code = code


class BadResults(Stop):
    """The results area does not hold what was expected (not a link failure)."""


def testos_mon():
    """waffle-boot's tools/testos_mon.py as a module, found through TESTOS_MON or
    WAFFLE_BOOT_DIR (as the timing suite finds it). Importing it opens nothing: it only defines
    its framing and its Monitor class; no bytecode is written beside it."""
    path = os.environ.get('TESTOS_MON')
    if not path and os.environ.get('WAFFLE_BOOT_DIR'):
        path = os.path.join(os.environ['WAFFLE_BOOT_DIR'], 'tools', 'testos_mon.py')
    if not path:
        sys.exit('set WAFFLE_BOOT_DIR (a waffle-boot checkout) or TESTOS_MON (its '
                 'tools/testos_mon.py): the unit is reached through it')
    if not os.path.isfile(path):
        sys.exit('no testos_mon.py at %s' % path)
    import importlib.util
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location('testos_mon', path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class UnitLink:
    """A unit's monitor over its serial port. The port is opened and set up by testos_mon.py's
    own Monitor class and every frame is made and read by its frame() and unframe(); the wait
    for the reply is its Monitor.call loop (testos_mon.py, `class Monitor`, `call`), except that
    a frame that fails its check stops the session instead of being passed over, and the wait
    ends with NoReply instead of leaving the program. NOT RUN AGAINST A UNIT YET."""

    audit_dir = None
    name = 'unit'

    def __init__(self, port=None):
        self.tm = testos_mon()
        self.mon = self.tm.Monitor(port or self.tm.find_port())

    retry = True

    def call(self, payload, timeout):
        self.send(payload)
        return self.recv(timeout)

    def send(self, payload):
        mon = self.mon
        mon.seq += 1
        os.write(mon.fd, self.tm.frame(payload, mon.seq))

    def drain(self, quiet=DRAIN_QUIET_S, limit=DRAIN_LIMIT_S):
        """Throw away whatever has come in, and whatever comes until the port has been quiet for
        `quiet` seconds (at most `limit`)."""
        import select
        import time
        mon = self.mon
        mon.rx = bytearray()
        end = time.monotonic() + limit
        while time.monotonic() < end:
            ready, _, _ = select.select([mon.fd], [], [], quiet)
            if not ready:
                return
            try:
                if not os.read(mon.fd, 4096):
                    return
            except OSError:
                return

    def recv(self, timeout):
        import select
        import time
        tm, mon = self.tm, self.mon
        end = time.monotonic() + timeout
        while True:
            while b'\0' in mon.rx:
                wire, _, rest = bytes(mon.rx).partition(b'\0')
                mon.rx = bytearray(rest)
                if not wire:
                    continue
                got = tm.unframe(wire)
                if got is None:
                    raise BadFrame('a frame that fails its check came back')
                if got[0] == tm.ID:         # the S-14 log shares the port
                    return got[1]
            left = end - time.monotonic()
            if left <= 0:
                raise NoReply('no reply within %.1f s' % timeout)
            ready, _, _ = select.select([mon.fd], [], [], min(left, 0.05))
            if ready:
                try:
                    data = os.read(mon.fd, 4096)
                except OSError:
                    raise NoReply('the serial port went away')
                if not data:
                    raise NoReply('the serial port went away')
                mon.rx += data

    def close(self):
        os.close(self.mon.fd)


class ReplayLink:
    """A finished emu-xy run's requests and replies (`replies(cdc.log)`), in order."""

    name = 'emu-xy replay'
    retry = False               # the emulator run sent each request once

    def __init__(self, pairs, audit_dir=None):
        self.pairs, self.pos, self.audit_dir = pairs, 0, audit_dir

    def call(self, payload, timeout):
        i = self.pos
        self.pos += 1
        if i >= len(self.pairs):
            raise Mismatch('request %d: the emulator run sent only %d' % (i + 1, len(self.pairs)))
        req, rep = self.pairs[i]
        if req != payload:
            raise Mismatch('request %d: the emulator run sent %s, the driver %s'
                           % (i + 1, req[:16].hex(), payload[:16].hex()))
        if rep is None:
            raise NoReply('the emulator run has no reply to request %d' % (i + 1))
        return rep

    def close(self):
        pass


class ChannelLink:
    """Frames over a byte channel with write(bytes) and read() -> bytes (b'' when nothing more
    comes): the same framing as the unit's, from this file's copy of it."""

    audit_dir = None

    def __init__(self, chan, name='fake monitor'):
        self.chan, self.name, self.seq, self.rx = chan, name, 0, bytearray()

    retry = True

    def call(self, payload, timeout):
        self.send(payload)
        return self.recv(timeout)

    def send(self, payload):
        self.seq += 1
        self.chan.write(frame(payload, self.seq))

    def drain(self):
        self.rx.clear()
        self.chan.read()

    def recv(self, timeout):
        while True:
            while b'\0' in self.rx:
                wire, _, rest = bytes(self.rx).partition(b'\0')
                self.rx = bytearray(rest)
                if not wire:
                    continue
                got = unframe(wire)
                if got is None:
                    raise BadFrame('a frame that fails its check came back')
                if got[1] == MON_ID:
                    return got[2]
            data = self.chan.read()
            if not data:
                raise NoReply('no reply within %.1f s' % timeout)
            self.rx += data

    def close(self):
        pass


def deny_ranges(core='master'):
    """The routine's own never-read list: the OTP controller's page, the flash window and
    reads.tsv's skip rows."""
    rows = [(0x20075000, 0x20075FFF), (0x40000000, 0x4FFFFFFF)]
    return rows + [(s, e) for s, e, c, _ in ranges(os.path.join(HERE, 'reads.tsv'), core)
                   if c == 'skip']


class FakeMonitor:
    """An in-process stand-in for the test OS's monitor (src/testos/readouts.c,
    opxy_testos_monitor) with a model of the read routine: it takes frames and answers PING,
    READ, LOAD, RUN and LAST as the monitor does, and refuses the rest. Registers read
    `regs[addr]`, or a value made from the address. Switches:
      drop      request numbers (from 1) whose reply never comes
      corrupt   request numbers whose reply comes with a byte changed
      late      request numbers whose reply comes late: only when the next request arrives,
                before that request's own reply (the monitor answers in order)
      hang      a block whose RUN never returns: nothing answers after it, and the run's note
                stays (as after the power switch)
      fault_reset  SEC0_FCTL and SEC0_SCTL7 read as a fault path that resets on a bus error
      runs      {block: RUN's return value}: records made up to that number (the emulator
                session's guess of a run it has seen); None for a block that hangs
      note      the note a routine that never returned left (magic, addr, arg)
    The second routine (passes.S) is modelled too, with registers that behave:
      faults    {addr: cause}: a read raises the exception (SEQSTAT's EXCAUSE takes the cause)
      on_fault  called as on_fault(fake, addr) after each such read: what it leaves behind
      wfaults   {addr: cause}: every write raises the exception and is not done
      wfault_once  {addr: cause}: the first write raises the exception and is not done
      ro        {addr: mask}: bits a write does not change
      w1c       {addr: mask}: bits a write of 1 clears and a write of 0 leaves
      allow     the mask routine's compiled-in list (mask_registers' form); default writes.tsv's
      clears    the fault-status routine's compiled-in clear list; default STATUS_CLEAR
    `ops` lists the opcodes received, `log` the frames as cdc.log lines, `writes` the register
    writes the modelled routines made."""

    def __init__(self, regs=None, drop=(), corrupt=(), hang=None, fault_reset=False,
                 runs=None, note=None, deny=None, late=(), faults=None, on_fault=None,
                 wfaults=None, wfault_once=None, ro=None, w1c=None, allow=None, clears=None):
        self.mem = bytearray(LOAD_END - BASE)
        self.regs = dict(regs or {})
        self.faults, self.on_fault = dict(faults or {}), on_fault
        self.wfaults, self.wfault_once = dict(wfaults or {}), dict(wfault_once or {})
        self.ro, self.w1c = dict(ro or {}), dict(w1c or {})
        self.allow = allow
        self.clears = clears if clears is not None else STATUS_CLEAR
        self.seqstat, self.writes = 0, []
        if fault_reset:
            self.regs[SEC_FCTL] = FCTL_EN | FCTL_SREN
            self.regs[SEC_SCTL7] = SCTL_FEN
        self.drop, self.corrupt, self.hang = set(drop), set(corrupt), hang
        self.late, self.held = set(late), b''
        self.runs, self.note = runs, note
        self.deny = deny if deny is not None else deny_ranges()
        self.rx, self.out = bytearray(), bytearray()
        self.n, self.dead, self.ops, self.log, self.t = 0, False, [], [], 0

    # the byte channel
    def write(self, data):
        self.t += 1000
        self.log.append('%d tx cdc %s' % (self.t, data.hex()))
        self.rx += data
        while b'\0' in self.rx:
            wire, _, rest = bytes(self.rx).partition(b'\0')
            self.rx = bytearray(rest)
            got = unframe(wire)
            if got is None or got[1] != MON_ID:
                continue
            self.request(got[0], got[2])

    def read(self):
        data = bytes(self.out)
        self.out.clear()
        return data

    def cdc_log(self, path):
        with open(path, 'w') as f:
            f.write('\n'.join(self.log) + '\n')

    def request(self, seq, p):
        self.n += 1
        self.ops.append(p[0])
        self.out += self.held
        self.held = b''
        if self.dead:
            return
        reply = self.answer(p)
        if reply is None or self.n in self.drop:
            return
        wire = frame(reply, seq, route=REPLY_ROUTE)
        if self.n in self.corrupt:
            k = len(wire) // 2
            wire = wire[:k] + bytes([wire[k] ^ 0x40 or 1]) + wire[k + 1:]
        self.t += 1000
        self.log.append('%d rx cdc %s' % (self.t, wire.hex()))
        if self.n in self.late:
            self.held = wire
            return
        self.out += wire

    def word(self, addr):
        if BASE <= addr < LOAD_END:
            return struct.unpack_from('<I', self.mem, addr - BASE)[0]
        return self.regs.get(addr, self.value(addr, 4))

    def value(self, addr, n):
        v = self.regs.get(addr)
        if v is None:
            v = (addr >> 4) * 0x01010101 if (addr >> 12) % 5 == 0 else 0
        return v & ((1 << (8 * n)) - 1)

    def answer(self, p):
        op = p[0]
        if op == MON_PING:
            return b'\0' + struct.pack('<I', MON_MAGIC)
        if op == MON_READ:
            if len(p) < 6:
                return b'\2'
            addr, k = struct.unpack('<IB', p[1:6])
            if addr & 3 or not 1 <= k <= 60:
                return b'\2'
            end = addr + 4 * k
            if addr < 0x20076000 and end > 0x20075000:
                return b'\1'
            if not (0x1FC00000 <= addr and end <= 0x30000000 or BASE <= addr and end <= LOAD_END):
                return b'\1'
            return b'\0' + b''.join(struct.pack('<I', self.word(addr + 4 * i)) for i in range(k))
        if op == MON_LOAD:
            addr = struct.unpack('<I', p[1:5])[0] if len(p) >= 6 else 0
            data = p[5:]
            if not data or addr < BASE or addr + len(data) > LOAD_END:
                return b'\1'
            self.mem[addr - BASE:addr - BASE + len(data)] = data
            return b'\0'
        if op == MON_RUN:
            if len(p) < 13:
                return b'\1'
            addr, arg, ms = struct.unpack('<III', p[1:13])
            if addr < BASE or addr >= LOAD_END - 0x100 or not 10 <= ms <= 30000:
                return b'\1'
            self.note = (0x52554E31, addr, arg)
            ret = self.routine(arg)
            if ret is None:
                self.dead = True
                return None
            self.put(RES_ADDR + 20, ret)        # R_RESULT, as the routine's way out writes it
            self.note = None
            return b'\0' + struct.pack('<I', ret)
        if op == MON_LAST:
            if self.note is None:
                return b'\0'
            r = b'\0' + struct.pack('<3I', *self.note)
            if len(p) >= 2 and p[1]:
                self.note = None
            return r
        return b'\2'

    # the read routine (sweep.S), on the plan in this memory
    def put(self, addr, *words):
        struct.pack_into('<%dI' % len(words), self.mem, addr - BASE, *words)

    def get(self, addr):
        return struct.unpack_from('<I', self.mem, addr - BASE)[0]

    def routine(self, arg):
        block = arg & 0xFFFF
        if block == self.hang:
            return None
        if arg & ARG_EMPTY:
            self.put(RES_ADDR + 8, 0)
        self.put(RES_ADDR, RES_MAGIC, VERSION)
        self.put(RES_ADDR + 12, block, self.get(RES_ADDR + 16) + 1)
        magic, version, nblocks, _ = struct.unpack_from('<4I', self.mem, PLAN_ADDR - BASE)
        if magic == PLAN2_MAGIC and version == VERSION:
            return self.routine2(arg)
        if magic != PLAN_MAGIC or version != VERSION:
            return ERR_BASE + 1
        if block >= nblocks:
            return ERR_BASE + 2
        fctl, sctl = self.word(SEC_FCTL), self.word(SEC_SCTL7)
        self.put(RES_ADDR + 24, fctl, sctl)
        if fctl & FCTL_EN and fctl & FCTL_SREN and sctl & SCTL_FEN:
            return ERR_BASE + 3
        first, nseg = struct.unpack_from('<2I', self.mem, PLAN_ADDR + 16 + 8 * block - BASE)
        segs = []
        for s in range(first, first + nseg):
            segs.append(struct.unpack_from('<3I', self.mem,
                                           PLAN_ADDR + 16 + 8 * nblocks + 12 * s - BASE))
        probes_n = sum(c for _, c, _ in segs)
        recs = []
        if self.runs is not None:
            n = self.runs.get(block, 1)
            if n is None:
                return None
            if n >= ERR_BASE:
                return n
            # made-up records: n - 1 of them over the block's probes, then the marker
            for i in range(n - 1):
                c = 1 if i < n - 2 else probes_n - (n - 2)
                recs.append([0, c, 0, ST_OK, 0, 0])
        else:
            for a, cnt, wst in segs:
                n, st = wst & 0xFF, wst >> 8
                last = None
                for k in range(cnt):
                    ad = a + k * st
                    if any(ad <= e and ad + n - 1 >= s for s, e in self.deny):
                        r = (ST_REFUSED, 0, 0, 0)
                    else:
                        v = self.value(ad, n)
                        r = (ST_OK, 0, v, v)
                    if last == r:
                        recs[-1][1] += 1
                    else:
                        recs.append([ad, 1, r[1], r[0], r[2], r[3]])
                        last = r
        recs.append([block, probes_n, 0, ST_BLOCK, 0, 0])
        return self.store(recs)

    def store(self, recs, ret=None):
        count = self.get(RES_ADDR + 8)
        if count + len(recs) > RES_MAX:
            return ERR_BASE + 4
        for i, (a, c, aux, st, v1, v2) in enumerate(recs):
            self.put(RES_ADDR + RES_HDR + 16 * (count + i), a, c << 16 | aux << 8 | st, v1, v2)
        self.put(RES_ADDR + 8, count + len(recs))
        return len(recs) if ret is None else ret

    # the second routine's registers
    class Fault(Exception):
        def __init__(self, cause):
            super().__init__(cause)
            self.cause = cause

    def rd(self, addr):
        if addr in self.faults:
            self.seqstat = (self.seqstat & ~0x3F) | self.faults[addr]
            if self.on_fault:
                self.on_fault(self, addr)
            raise FakeMonitor.Fault(self.faults[addr])
        return self.value(addr, 4)

    def wr(self, addr, v):
        once = self.wfault_once.pop(addr, None)
        cause = self.wfaults.get(addr, once)
        if cause is not None:
            self.seqstat = (self.seqstat & ~0x3F) | cause
            raise FakeMonitor.Fault(cause)
        self.writes.append((addr, v))
        old = self.value(addr, 4)
        ro, w1c = self.ro.get(addr, 0), self.w1c.get(addr, 0)
        new = (old & ro) | (v & ~ro & ~w1c) | (old & w1c & ~v)
        self.regs[addr] = new & 0xFFFFFFFF

    def routine2(self, arg):
        """passes.S on the plan in this memory (its MODE is the plan's)."""
        block = arg & 0xFFFF
        q = PLAN_ADDR - BASE
        _, _, mode, count, items = struct.unpack_from('<5I', self.mem, q)
        if block >= count:
            return ERR_BASE + 2
        fctl, sctl = self.word(SEC_FCTL), self.word(SEC_SCTL7)
        self.put(RES_ADDR + 24, fctl, sctl)
        if fctl & FCTL_EN and fctl & FCTL_SREN and sctl & SCTL_FEN:
            return ERR_BASE + 3
        if mode == 2 and not arg & ARG_ARMED:
            return ERR_BASE + 7
        recs = []
        if self.runs is not None:
            # made-up records (the emulator session's guess): the first counts every entry
            n = self.runs.get(block, 2)
            if n is None or n >= ERR_BASE:
                return n
            if mode == 1:
                clear = len(self.clears) if arg & ARG_CLEAR else 0
                total = clear + 2 * items + 3
            else:
                total = struct.unpack_from('<I', self.mem, q + 24 + 8 * block)[0]
            recs = [[0, total if i == 0 else 0, 0, ST_MDATA, 0, 0] for i in range(n - 1)]
            recs.append([block, total, 0, ST_BLOCK, 0, 0])
            return self.store(recs)

        def read(a):
            try:
                return ST_OK, 0, self.rd(a)
            except FakeMonitor.Fault as e:
                return ST_EXC, e.cause, 0
        if mode == 1:
            stat = struct.unpack_from('<%dI' % items, self.mem, q + 20)
            target = struct.unpack_from('<I', self.mem, q + 20 + 4 * items + 8 * block)[0]

            def status():
                for a in stat:
                    if a == 0:
                        recs.append([0, 1, 0, ST_OK, self.seqstat, 0])
                    else:
                        st, aux, v = read(a)
                        recs.append([a, 1, aux, st, v, 0])
            if arg & ARG_CLEAR:
                for a, v, _, _ in self.clears:
                    try:
                        self.wr(a, v)
                        recs.append([a, 1, 0, ST_CLEAR, v, 0])
                    except FakeMonitor.Fault as e:
                        recs.append([a, 1, e.cause, ST_EXC, v, 0])
            status()
            if any(s <= target <= e for s, e in self.deny):
                recs.append([target, 1, 0, ST_REFUSED, 0, 0])
                hst = ST_NOEXC
            else:
                st, aux, v = read(target)
                recs.append([target, 1, aux, st, v, self.seqstat if st == ST_EXC else 0])
                hst = ST_OK if st == ST_EXC else ST_NOEXC
            for a in (DSTAT_ADDR, FADDR_ADDR):
                recs.append([a, 1, 0, hst, self.value(a, 4) if hst == ST_OK else 0, 0])
            status()
            recs.append([block, len(recs), 0, ST_BLOCK, 0, 0])
            return self.store(recs)
        # mode 2: the mask pass
        allow = {a: keep for a, _, _, _, keep in (self.allow if self.allow is not None
                                                   else mask_registers())}
        first, n = struct.unpack_from('<2I', self.mem, q + 20 + 8 * block)
        regs = [struct.unpack_from('<3I', self.mem, q + 20 + 8 * count + 12 * k)
                for k in range(first, first + n)]
        done, ret = 0, None
        for a, width, pat in regs:
            done += 1
            saved = ones = zeros = rest = 0
            fstep = rstep = cause = 0
            keep = allow.get(a)
            if keep is None:
                st, cause = ST_REFUSED, 1
            elif pat & keep:
                st, cause = ST_REFUSED, 2
            elif any(s <= a <= e for s, e in self.deny):
                st, cause = ST_REFUSED, 3
            elif width != 4:
                st, cause = ST_REFUSED, 4
            else:
                try:
                    saved = self.rd(a)
                except FakeMonitor.Fault as e:
                    st, fstep, cause = ST_EXC, 1, e.cause
                else:
                    if saved & keep:
                        st = ST_BUSY
                    else:
                        try:
                            step = 2
                            self.wr(a, pat)
                            step = 3
                            ones = self.rd(a)
                            step = 4
                            self.wr(a, 0)
                            step = 5
                            zeros = self.rd(a)
                        except FakeMonitor.Fault as e:
                            fstep, cause = step, e.cause
                        try:
                            step = 6
                            self.wr(a, saved)
                            step = 7
                            rest = self.rd(a)
                            step = 8
                            if rest != saved:
                                raise FakeMonitor.Fault(None)
                            st = ST_EXC if fstep else ST_OK
                        except FakeMonitor.Fault as e:
                            st, rstep = ST_RFAIL, step
                            if not fstep and e.cause is not None:
                                cause = e.cause
            recs.append([a, 1, cause, st, saved, pat])
            recs.append([ones, 0, fstep | rstep << 3, ST_MDATA, zeros, rest])
            if st == ST_RFAIL:
                ret = ERR_BASE + 6
                break
        recs.append([block, done, 0, ST_BLOCK, 0, 0])
        return self.store(recs, ret)


def describe(p):
    """A request in words, for the session log."""
    if p[0] == MON_READ:
        a, k = struct.unpack('<IB', p[1:6])
        return 'READ %08x x%d' % (a, k)
    return MON_NAMES.get(p[0], 'request %d' % p[0])


def block_span(lst):
    """The lowest and highest address a block's routine reads, or None."""
    read = [(a, n) for a, n, c, _ in lst if c not in ('skip', 'labelled')]
    if not read:
        return None
    return min(a for a, _ in read), max(a + n - 1 for a, n in read)


class Session:
    """The read pass over a link, request by request: PING, LAST (the note of a routine that
    never returned, read without clearing it), the pre-flight reads of SEC0_FCTL and SEC0_SCTL7,
    LOAD of the routine and the plan, then per block RUN under the monitor's watchdog, READ of
    the results header and of the block's records, the records and the session log written to
    disk, the next block. A block that does not answer stops the session and is logged as hung.

    The session's directory holds session.json (each block's state: done, hung or failed, and
    what happened) and records.tsv (each finished block's raw records); the record file is
    written once every block is done or hung."""

    def __init__(self, link, image, info, plan_data, blocks, sdir, out, meta, watch=False,
                 allow_fault_reset=False, echo=None, say=print, core='master', pass_='read',
                 rows=None, flags=0):
        self.link, self.image, self.info, self.plan_data = link, image, info, plan_data
        self.blocks, self.sdir, self.out, self.meta = blocks, sdir, out, meta
        self.watch, self.allow_fault_reset = watch, allow_fault_reset
        self.echo, self.say = echo, say
        self.core = core
        # the pass: its rows, and the RUN argument's bits it sets (and the guard allows)
        self.pass_, self.rows, self.flags = pass_, rows or rows_from, flags
        self.sent = []
        self.count = None           # records in the unit's results area, once known
        self.cur = None             # the block under way, for the log's retry events
        self.repeats = 0            # requests sent again in the block under way
        self.note = None            # the monitor's note, as start() read it
        self.log_path = os.path.join(sdir, 'session.json')
        self.rec_path = os.path.join(sdir, 'records.tsv')
        self.log = None

    # --- requests
    def guard(self, p):
        """Refuse any request the read pass does not need: only PING, READ, LOAD, RUN and LAST;
        LOAD only into the routine's and the plan's place; READ only of the SEC's two fault
        registers and the results area; RUN only of the routine; LAST never clearing the note.
        Nothing here writes a register, the flash or the OTP. The monitor's RUN itself writes
        and deletes a note on the internal drive, the yaffs2 volume on the eMMC (README.md):
        the one write the read pass cannot avoid with today's monitor.

        The other passes send the same requests. A RUN's argument may carry only the block, the
        watch and empty bits and the bits this session's pass sets: the fault-status probe's
        clear bit only when it was asked for, the mask pass's armed bit only in a mask session
        (which `sweep.py unit` starts only with the owner's go for its tier)."""
        op = p[0]
        if op not in MON_NAMES:
            raise Stop('refused to send monitor request %d: the read pass sends only %s'
                       % (op, ', '.join(MON_NAMES.values())))
        if op == MON_LOAD:
            a = struct.unpack('<I', p[1:5])[0]
            if not (BASE <= a and a + len(p) - 5 <= RES_ADDR):
                raise Stop('refused to LOAD %d bytes at %08x: only the routine and the plan '
                           '(%08x to %08x)' % (len(p) - 5, a, BASE, RES_ADDR))
        elif op == MON_READ:
            a, k = struct.unpack('<IB', p[1:6])
            if not ((a in (SEC_FCTL, SEC_SCTL7) and k == 1)
                    or (RES_ADDR <= a and a + 4 * k <= LOAD_END)):
                raise Stop('refused to READ %d words at %08x: the read pass reads only the SEC '
                           'fault registers and the results area' % (k, a))
        elif op == MON_RUN:
            a, arg, ms = struct.unpack('<III', p[1:13])
            if a != self.info['entry'] or ms != RUN_MS:
                raise Stop('refused to RUN %08x for %d ms: only the routine at %08x'
                           % (a, ms, self.info['entry']))
            allowed = 0xFFFF | ARG_WATCH | ARG_EMPTY | self.flags
            if arg & ~allowed:
                raise Stop('refused to RUN with argument %08x: the %s pass sets no bit %08x'
                           % (arg, self.pass_, arg & ~allowed))
        elif op == MON_LAST:
            if p != bytes([MON_LAST, 0]):
                raise Stop('refused to clear the run note: that is a write to the drive')

    def send(self, what, payload):
        self.guard(payload)
        self.sent.append((what, payload))
        if self.echo:
            self.echo(what, payload)

    def req(self, what, payload, timeout=REPLY_S):
        """Send a request and wait for its reply. PING, READ and LAST without clearing are safe
        to send again: they change nothing in the unit, and between two tries nothing else runs,
        so every try of one request gets the same answer. On no reply or a damaged frame such a
        request is tried again, ATTEMPTS times in all; RUN and LOAD never are.

        Keeping requests and replies in step: the monitor's replies carry its own sequence
        number, not the request's, so the driver pairs them by order. The monitor serves one
        request at a time over one USB stream, so its replies come in the order of the requests,
        each at most once (a lost one never comes). Before a retry the input is drained (thrown
        away until the port is quiet). A reply to an earlier try may still come after that: it
        comes before the retry's own reply and has the same bytes, so whichever is taken as the
        answer, the answer is right; what is left is at most one surplus copy per failed try,
        waiting in the stream. So after a retried request answers, a probe whose reply cannot
        equal that answer is sent (PING; LAST if the answer is PING's own MON1): replies equal to
        the answer are surplus copies and are thrown away (at most one per failed try), and the
        probe's reply is the last thing the monitor sent. Anything else stops the session."""
        retry = (getattr(self.link, 'retry', False)
                 and (payload[0] in (MON_PING, MON_READ)
                      or payload == bytes([MON_LAST, 0])))
        tries = ATTEMPTS if retry else 1
        for n in range(1, tries + 1):
            self.send(what, payload)
            try:
                r = self.link.call(payload, timeout)
            except Mismatch:
                raise
            except LinkError as e:
                if n == tries:
                    if n > 1:
                        raise type(e)('%s; %d tries' % (e, n))
                    raise
                self.repeats += 1
                self.log_retry('%s: try %d of %d (try %d: %s)'
                               % (describe(payload), n + 1, tries, n, e))
                self.link.drain()
                continue
            if n > 1:
                self.resync(r, n - 1)
            return r

    def resync(self, answer, failed):
        """After a retried request answered `answer`: the stream back in step (see req)."""
        if answer == PING_REPLY:
            what, probe = 'last', bytes([MON_LAST, 0])

            def own(r):
                return r[:1] == b'\0' and len(r) in (1, 13)
        else:
            what, probe = 'ping', bytes([MON_PING])

            def own(r):
                return r == PING_REPLY
        self.send(what + ' (in step?)', probe)
        surplus = 0
        try:
            r = self.link.call(probe, REPLY_S)
            while not own(r):
                if r != answer or surplus == failed:
                    raise Stop('after a request was sent again, the monitor\'s replies are out of '
                               'step (%s came back): the session stops; --resume goes on'
                               % (r.hex() or 'an empty reply'))
                surplus += 1
                r = self.link.recv(REPLY_S)
        except LinkError as e:
            raise Stop('after a request was sent again, the monitor did not answer %s (%s): the '
                       'session stops; --resume goes on' % (what, e))
        self.log_retry('in step again: %s answered%s' % (
            what.upper(), ', %d late copies thrown away' % surplus if surplus else ''))

    def log_retry(self, note):
        if self.log is None:
            return
        self.log['events'].append([self.cur, 'retry', note])
        self.save_log()

    def checked(self, what, payload, timeout=REPLY_S):
        try:
            r = self.req(what, payload, timeout)
        except Mismatch:
            raise
        except LinkError as e:
            raise Stop('the monitor did not answer %s (%s): the unit may have stopped. Switch it '
                       'off with the power switch and on again (no register, flash or OTP was '
                       'written), start the test OS again and run with --resume' % (what, e))
        if not r or r[0] != 0:
            raise Stop('the monitor answered %s with %s' % (
                what, MON_STATUS.get(r[0], r[0]) if r else 'nothing'))
        return r[1:]

    def read(self, addr, k):
        r = self.checked('read', bytes([MON_READ]) + struct.pack('<IB', addr, k))
        if len(r) != 4 * k:
            raise Stop('READ %08x answered %d bytes for %d words' % (addr, len(r), k))
        return list(struct.unpack('<%dI' % k, r))

    # --- the session log
    def ident(self):
        ident = {'format': SESSION_FORMAT, 'core': self.core,
                 'probe': '%s v%d' % (self.info['sha'], VERSION),
                 'plan': hashlib.sha256(self.plan_data).hexdigest()[:16],
                 'blocks': len(self.blocks)}
        if self.pass_ != 'read':
            ident['pass'] = self.pass_
            ident['flags'] = self.flags
        return ident

    def load_log(self):
        if not os.path.exists(self.log_path):
            return None
        with open(self.log_path) as f:
            return json.load(f)

    def save_log(self):
        os.makedirs(self.sdir, exist_ok=True)
        tmp = self.log_path + '.new'
        with open(tmp, 'w') as f:
            json.dump(self.log, f, indent=1, sort_keys=True)
            f.write('\n')
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, self.log_path)

    def mark(self, i, state, note):
        self.log['state'][str(i)] = state
        self.log['events'].append([i, state, note])
        self.save_log()

    def states(self):
        return {int(k): v for k, v in self.log['state'].items()}

    def open_log(self, resume=False, skip_hung=False):
        """The session's log, new or carried on, and the blocks this run is to do, in order."""
        old = self.load_log()
        ident = self.ident()
        if old is not None and not (resume or skip_hung):
            st = {int(k): v for k, v in old['state'].items()}
            raise Stop('a session is under way in %s (%d blocks done, hung: %s): --resume to carry '
                       'on after the last block it ran, --skip-hung to start the pass again '
                       'leaving out the hung blocks, or another --session'
                       % (self.sdir, sum(1 for v in st.values() if v == 'done'),
                          ', '.join(str(b) for b in sorted(st) if st[b] == 'hung') or 'none'))
        if old is not None:
            have = {k: old.get(k) for k in ident}
            if have != ident:
                raise Stop('the session in %s was made with another routine or plan (%s), not '
                           'this one (%s): use another --session' % (self.sdir, have, ident))
        n = len(self.blocks)
        if old is None and resume:
            raise Stop('--resume: no session in %s' % self.sdir)
        if old is None or resume:
            self.log = old or dict(ident, state={}, events=[], next=0)
            st = self.states()
            start = self.log['next'] if resume else 0
            todo = [i for i in range(n) if st.get(i) == 'failed' and i < start]
            todo += [i for i in range(start, n) if st.get(i) not in ('done', 'hung')]
        else:
            # --skip-hung: the pass again from the start, the hung blocks left out; the old log
            # and records are kept beside the new ones
            k = 1
            while os.path.exists(os.path.join(self.sdir, 'session-%d.json' % k)):
                k += 1
            os.replace(self.log_path, os.path.join(self.sdir, 'session-%d.json' % k))
            if os.path.exists(self.rec_path):
                os.replace(self.rec_path, os.path.join(self.sdir, 'records-%d.tsv' % k))
            # a block left running counts as hung here: no note was read to clear it
            hung = sorted(int(b) for b, v in old['state'].items() if v in ('hung', 'running'))
            self.log = dict(ident, state={}, events=[], next=0)
            for b in hung:
                self.log['state'][str(b)] = 'hung'
                self.log['events'].append([b, 'hung', 'hung in session-%d.json: left out' % k])
            todo = [i for i in range(n) if i not in hung]
        self.save_log()
        return todo

    def append_records(self, i, recs):
        with open(self.rec_path, 'a') as f:
            f.write('# block %d\n' % i)
            for a, c, aux, st, v1, v2 in recs:
                f.write('%d\t%08x\t%d\t%02x\t%02x\t%08x\t%08x\n' % (i, a, c, aux, st, v1, v2))
            f.flush()
            os.fsync(f.fileno())

    def stored_records(self):
        """{block: [records]} of records.tsv; a block written twice keeps its last records."""
        out, cur = {}, None
        if not os.path.exists(self.rec_path):
            return out
        with open(self.rec_path) as f:
            for line in f:
                if line.startswith('# block '):
                    cur = int(line.split()[2])
                    out[cur] = []
                    continue
                p = line.split()
                out[cur].append((int(p[1], 16), int(p[2]), int(p[3], 16), int(p[4], 16),
                                 int(p[5], 16), int(p[6], 16)))
        return out

    # --- the steps
    def ping(self):
        r = self.checked('ping', bytes([MON_PING]))
        if r != struct.pack('<I', MON_MAGIC):
            raise Stop("PING's answer is %s, not the monitor's MON1: is the test OS with its "
                       "monitor (waffle-test-mon.ldr) running?" % r.hex())

    def last(self):
        """The note of a routine that never returned, (addr, arg), or None."""
        r = self.checked('last', bytes([MON_LAST, 0]))
        if len(r) < 12:
            return None
        magic, addr, arg = struct.unpack('<3I', r[:12])
        return addr, arg

    def preflight(self):
        fctl = self.read(SEC_FCTL, 1)[0]
        sctl = self.read(SEC_SCTL7, 1)[0]
        armed = fctl & FCTL_EN and fctl & FCTL_SREN and sctl & SCTL_FEN
        self.say('pre-flight: SEC0_FCTL %08x, SEC0_SCTL7 %08x: a bus error %s reset the unit'
                 % (fctl, sctl, 'WOULD' if armed else 'would not'))
        if armed and not self.allow_fault_reset:
            raise Stop('stopped before loading anything: the SEC would reset the unit on a bus '
                       'error (SEC0_FCTL.EN and .SREN with SEC0_SCTL7.FEN set). Nothing was run. '
                       '--allow-fault-reset goes on past this check; the routine still makes its '
                       'own and refuses to run')
        return fctl, sctl

    def load(self):
        for base, data in ((BASE, self.image), (PLAN_ADDR, self.plan_data)):
            for off in range(0, len(data), LOAD_CHUNK):
                self.checked('load', bytes([MON_LOAD]) + struct.pack('<I', base + off)
                             + data[off:off + LOAD_CHUNK])

    def run_block(self, i):
        name, lst = self.blocks[i]
        span = block_span(lst)
        where = '%s, %08x to %08x' % (name, span[0], span[1]) if span else name
        probes_n = sum(1 for _, _, c, _ in lst if c not in ('skip', 'labelled'))
        # the results area emptied by the first run of a session, and before a block whose
        # records might not fit (every earlier block's are on disk already); the mask pass
        # writes two records a register
        most = 2 * probes_n + 1 if self.pass_ == 'mask' else probes_n + 1
        first = self.count is None or self.count + most > RES_MAX
        arg = i | (ARG_WATCH if self.watch else 0) | (ARG_EMPTY if first else 0) | self.flags
        self.log['next'] = i
        self.mark(i, 'running', 'RUN %08x(%08x)' % (self.info['entry'], arg))
        try:
            r = self.req('run %d' % i, bytes([MON_RUN])
                         + struct.pack('<III', self.info['entry'], arg, RUN_MS),
                         RUN_MS / 1000 + RUN_SLACK_S)
        except Mismatch:
            raise
        except BadFrame as e:
            self.mark(i, 'failed', 'the answer to RUN was damaged (%s)' % e)
            raise Stop('block %d: the answer to its RUN came back damaged (%s): the block ran, '
                       'but what it returned is not known. The session stops; --resume runs it '
                       'again' % (i, e))
        except LinkError as e:
            self.log['next'] = i + 1
            self.mark(i, 'hung', 'no answer to RUN (%s)' % e)
            raise Stop('BLOCK %d DID NOT ANSWER (%s): %s.\nThe unit is stuck, most likely on a '
                       'bus read that never completes. Switch it off with the power switch and '
                       'on again: its normal start comes back (no register, flash or OTP was '
                       'written; the monitor\'s run note on the drive names the block). '
                       'Block %d is marked hung in %s. To go on, start the test OS again and run '
                       'with --resume (carries on after it) or --skip-hung (the pass again '
                       'without it).' % (i, e, where, i, self.log_path), code=2)
        if not r or r[0] != 0 or len(r) != 5:
            self.mark(i, 'failed', 'RUN answered %s' % (r.hex() if r else 'nothing'))
            raise Stop('the monitor refused RUN of block %d: %s'
                       % (i, MON_STATUS.get(r[0], r[0]) if r else 'nothing'))
        ret = struct.unpack('<I', r[1:5])[0]
        if ret == ERR_BASE + 6:
            self.restore_failed(i, 0 if first else self.count)
        if ret >= ERR_BASE:
            why = ROUTINE_ERRORS.get(ret - ERR_BASE, 'error %#x' % ret)
            self.mark(i, 'failed', 'the routine returned %08x: %s' % (ret, why))
            raise Stop('block %d: the routine returned %08x: %s' % (i, ret, why))
        try:
            return self.read_block(i, 0 if first else self.count, ret, probes_n)
        except Stop as e:
            if self.states().get(i) == 'running':
                self.mark(i, 'failed', '%s (RUN returned %d): %s' % (NOT_READ_BACK, ret, e))
            raise

    def restore_failed(self, i, base):
        """The mask pass's routine returned a failed restore for block i: its records so far are
        read back and kept, the block logged `restore-failed`, and the session stops loudly."""
        detail = 'its records could not be read back'
        try:
            hdr = self.read(RES_ADDR, RES_HDR // 4)
            n = hdr[2] - base if hdr[0] == RES_MAGIC and hdr[2] >= base else 0
            words = []
            addr = RES_ADDR + RES_HDR + 16 * base
            for off in range(0, 4 * n, READ_WORDS):
                words += self.read(addr + 4 * off, min(READ_WORDS, 4 * n - off))
            recs = [(words[k], words[k + 1] >> 16, (words[k + 1] >> 8) & 0xFF,
                     words[k + 1] & 0xFF, words[k + 2], words[k + 3])
                    for k in range(0, len(words), 4)]
            self.append_records(i, recs)
            body = [r for r in recs if r[3] != ST_BLOCK]
            for k in range(0, len(body) - 1, 2):
                (a, _, aux, st, saved, pat), (ones, _, baux, _, zeros, rest) = body[k:k + 2]
                if st == ST_RFAIL:
                    rstep = (baux >> 3) & 0xF
                    detail = ('%08x: saved %08x, wrote %08x (read %08x) and 0 (read %08x), then '
                              'the saved value: %s (read back %08x)'
                              % (a, saved, pat, ones, zeros, MASK_STEPS.get(rstep, rstep), rest))
        except Stop as e:
            detail += ' (%s)' % e
        self.mark(i, 'restore-failed', 'RESTORE FAILED: %s' % detail)
        raise Stop('BLOCK %d (%s): A RESTORE FAILED.\n  %s\nThat register may no longer hold '
                   'the value it had. The routine ran nothing after it. Switch the unit off with '
                   'the power switch and on again: every register returns to its reset value. '
                   'The session will not go on (not even with --resume) until the failure is '
                   'understood; its records are in %s.' % (i, self.blocks[i][0], detail,
                                                          self.rec_path), code=3)

    def read_block(self, i, base, ret, probes_n, readback=False):
        """The results header and block i's `ret` records from record `base`; checked, written
        to records.tsv and the block logged done."""
        hdr = self.read(RES_ADDR, RES_HDR // 4)
        if hdr[0] != RES_MAGIC or hdr[1] != VERSION or hdr[2] != base + ret or hdr[3] != i:
            raise BadResults('block %d: the results header (%s) is not that of this run: %d records '
                       'expected' % (i, ' '.join('%08x' % w for w in hdr[:4]), base + ret))
        words = []
        addr = RES_ADDR + RES_HDR + 16 * base
        total = 4 * ret
        for off in range(0, total, READ_WORDS):
            words += self.read(addr + 4 * off, min(READ_WORDS, total - off))
        recs = []
        for k in range(ret):
            a, inf, v1, v2 = words[4 * k:4 * k + 4]
            recs.append((a, inf >> 16, (inf >> 8) & 0xFF, inf & 0xFF, v1, v2))
        body = recs[:-1]
        ok = (recs and recs[-1][3] == ST_BLOCK and recs[-1][0] == i
              and recs[-1][1] == probes_n and all(r[3] != ST_BLOCK for r in body)
              and sum(r[1] for r in body) == probes_n)
        if not ok:
            raise BadResults('block %d: its %d records do not end with its marker or do not cover its '
                       '%d probes' % (i, ret, probes_n))
        self.count = base + ret
        self.append_records(i, recs)
        self.log['next'] = i + 1
        self.mark(i, 'done', '%d records%s' % (ret, ', read back' if readback else ''))
        return recs

    def read_back_candidate(self):
        """The block whose RUN an earlier session saw answered but whose records it could not
        read back, if it was the last block run: (block, the record its results start at, RUN's
        return value or None when the log does not say). Else None. The start is worked out
        from the log: a RUN that empties the results area starts at 0, any other where the
        records of the blocks before it ended."""
        cur, start, last = 0, {}, None
        for b, state, note in self.log['events']:
            if state == 'running':
                m = re.match(r'RUN [0-9a-f]{8}\(([0-9a-f]{8})\)$', note)
                if not m:
                    return None
                arg = int(m.group(1), 16)
                start[b] = 0 if arg & ARG_EMPTY else cur
                last = b
            elif state == 'done':
                m = re.match(r'(\d+) records', note)
                if b in start and m:
                    cur = start[b] + int(m.group(1))
        if last is None or self.states().get(last) != 'failed':
            return None
        final = [e for e in self.log['events'] if e[0] == last and e[1] != 'retry'][-1]
        if final[1] != 'failed' or not final[2].startswith(NOT_READ_BACK):
            return None
        m = re.match(re.escape(NOT_READ_BACK) + r' \(RUN returned (\d+)\)', final[2])
        return last, start[last], int(m.group(1)) if m else None

    def read_back(self, i, cand):
        """Block i's records from the results area, where its RUN in an earlier session left
        them; None when the area does not show that they are still there."""
        _, base, ret = cand
        name, lst = self.blocks[i]
        probes_n = sum(1 for _, _, c, _ in lst if c not in ('skip', 'labelled'))
        if self.note is not None:
            return None             # a routine ran since and never returned
        hdr = self.read(RES_ADDR, RES_HDR // 4)
        got = hdr[5]                # R_RESULT: what the last run returned
        if (hdr[0] != RES_MAGIC or hdr[1] != VERSION or hdr[3] != i or got >= ERR_BASE
                or got < 1 or hdr[2] != base + got or (ret is not None and got != ret)):
            return None
        try:
            return self.read_block(i, base, got, probes_n, readback=True)
        except BadResults:
            return None

    def start(self):
        """PING, the note, the pre-flight reads, the routine and the plan."""
        self.ping()
        note = self.note = self.last()
        if note:
            addr, arg = note
            b = arg & 0xFFFF
            self.say('the monitor holds a note: a routine never returned, %08x(%08x)%s'
                     % (addr, arg, ', block %d of this pass' % b
                        if addr == self.info['entry'] and b < len(self.blocks) else ''))
        # a block an earlier session left running: hung if the note names it, else it returned
        # and its results were lost with the session (run it again)
        for b, v in sorted(self.states().items()):
            if v == 'running':
                if note and note[0] == self.info['entry'] and note[1] & 0xFFFF == b:
                    self.mark(b, 'hung', 'the monitor\'s note: it never returned')
                else:
                    self.mark(b, 'failed', 'left running by an earlier session; no note')
        self.preflight()
        self.load()

    def run(self, resume=False, skip_hung=False, first_only=False):
        """The whole session; the record file when the pass is complete, else None."""
        todo = self.open_log(resume, skip_hung)
        failed = [b for b, v in sorted(self.states().items()) if v == 'restore-failed']
        if failed:
            raise Stop('a restore failed in block %d of the session in %s: it does not go on. '
                       'Understand the failure first; a new session needs another --session'
                       % (failed[0], self.sdir), code=3)
        if first_only:
            if self.states().get(0) == 'done' or 0 not in todo:
                raise Stop('--first-block-only: block 0 is done already in %s' % self.sdir)
            todo = [0]
        if not todo:
            return self.finish()
        cand = self.read_back_candidate() if resume else None
        self.start()
        for i in todo:
            if self.states().get(i) == 'hung':
                continue
            name = self.blocks[i][0]
            self.cur, self.repeats = i, 0
            recs, how = None, ''
            if cand and cand[0] == i and self.states().get(i) == 'failed':
                recs = self.read_back(i, cand)
                if recs is not None:
                    how = 'read back: its RUN was answered in an earlier session'
                else:
                    self.say('block %d: the results area no longer holds its records: run again'
                             % i)
            cand = None
            if recs is None:
                recs = self.run_block(i)
            notes = [how] if how else []
            if self.repeats:
                notes.append('%d request%s repeated' % (self.repeats,
                                                         '' if self.repeats == 1 else 's'))
            self.say('block %3d %-24s %5d records%s' % (
                i, name, len(recs), ' (%s)' % '; '.join(notes) if notes else ''))
        if first_only:
            return None
        return self.finish()

    def finish(self):
        st = self.states()
        left = [i for i in range(len(self.blocks)) if st.get(i) not in ('done', 'hung')]
        if left:
            self.say('%d blocks not done yet (first: %d): run again with --resume'
                     % (len(left), left[0]))
            return None
        stored = self.stored_records()
        recs = []
        for i in range(len(self.blocks)):
            if st.get(i) == 'done':
                recs += stored[i]
        rows = self.rows(self.blocks, recs)
        if self.link.audit_dir:
            add_emu_classes(rows, self.link.audit_dir)
        write_records(self.out, self.meta, rows)
        self.say(summary(self.out, rows, 0, sum(1 for v in st.values() if v == 'hung')))
        return self.out


def block_rows(blocks, i, recs):
    """The record file's rows of block i alone, from its records."""
    keys = {(a, n) for a, n, _, _ in blocks[i][1]}
    return [r for r in rows_from(blocks, recs) if (r[0], r[1]) in keys]


def side_by_side(rows, emu_path):
    """Lines of block rows beside the emulator record file's, and how many differ."""
    emu_rows = read_records(emu_path)[1] if emu_path and os.path.exists(emu_path) else None
    lines, diff = [], 0
    lines.append('%-8s %-5s %-10s %-10s   %-10s %-10s' % ('addr', 'width', 'unit', 'value',
                                                         'emu-xy', 'value'))
    for a, n, step, res, val, cls in rows:
        e = emu_rows.get((a, 8 * n, step)) if emu_rows is not None else None
        er, ev = (e[0], e[1]) if e else ('-', '-')
        same = e is not None and (er, ev) == (res, val)
        if emu_rows is not None and not same:
            diff += 1
        lines.append('%08x %-5d %-10s %-10s   %-10s %-10s%s' % (
            a, 8 * n, res, val, er, ev, '' if same or emu_rows is None else '  DIFFERS'))
    return lines, diff, emu_rows is not None


def unit_meta(info, bootloader=None, testos=None, label=None):
    return dict(side='unit', core='master', point='p2-monitor', pass_='read',
                probe='%s v%d' % (info['sha'], VERSION),
                chain='first-stage=factory waffle-boot=%s testos=%s start=ram-boot'
                      % (sha16(bootloader) if bootloader else 'unknown',
                         sha16(testos) if testos else 'unknown'),
                unit=label)


def built():
    """The routine (built now), its bytes, the plan's blocks and bytes."""
    info = build()
    blocks = plan('master')
    with open(os.path.join(BUILD, 'plan-master.bin'), 'rb') as f:
        plan_data = f.read()
    with open(os.path.join(BUILD, 'sweep.bin'), 'rb') as f:
        image = f.read()
    return info, image, blocks, plan_data


OWNERS_GO = '--i-have-the-owners-go-for-tier'


def unit(a):
    """`sweep.py unit`: a pass on a unit, closed loop, or --dry-run. The mask pass prints every
    register it will write before anything else, and opens the device only with the owner's go
    for its tier (OWNERS_GO)."""
    p = getattr(a, 'pass_', None) or 'read'
    if p == 'read':
        info, image, blocks, plan_data = built()
        spec = dict(name='read', rows=rows_from, flags=0, allow=None)
    else:
        spec = pass_spec(p, records=getattr(a, 'records', None),
                         clear=getattr(a, 'clear_status', False))
        info, image, blocks, plan_data = spec['info'], spec['image'], spec['blocks'], spec['plan']
        for line in pass_lines(spec):
            print(line)
    if p == 'mask' and not a.dry_run and getattr(a, 'owners_go', None) != MASK_TIER:
        print('the mask pass WRITES the registers above. It opens the unit only with %s %s, '
              'given when the owner has said go for tier %s in this session; nothing was opened'
              % (OWNERS_GO, MASK_TIER, MASK_TIER), file=sys.stderr)
        return 2
    sdir = a.session or os.path.join(BUILD, 'unit-session' + ('' if p == 'read' else '-' + p))
    out = a.out or os.path.join(BUILD, 'unit-master-p2-%s.tsv' % p)
    meta = with_pass(unit_meta(info, a.bootloader, a.testos, a.unit_label),
                     spec if p != 'read' else None)
    kw = dict(pass_=p, rows=spec['rows'], flags=spec['flags'])
    if a.first_block_only and p not in ('read', 'dense'):
        sys.exit('--first-block-only is for the read and dense passes')
    if a.dry_run:
        # Nothing is opened: the replies come from the fake monitor, so the reads after each
        # RUN are sized by its made-up records, not by what a unit would return.
        import tempfile
        n = [0]

        def echo(what, payload):
            n[0] += 1
            print('%5d %-8s %s' % (n[0], what, frame(payload, n[0]).hex()))
        with tempfile.TemporaryDirectory() as d:
            s = Session(ChannelLink(FakeMonitor(allow=spec['allow']), 'dry run'), image, info,
                        plan_data, blocks, os.path.join(d, 's'), os.path.join(d, 'out.tsv'),
                        meta, a.watch_hwerr, a.allow_fault_reset, echo=echo,
                        say=lambda *x: None, **kw)
            try:
                s.run(first_only=a.first_block_only)
            except Stop as e:
                print('dry run stopped: %s' % e)
        print('dry run: %d frames; no device was opened. The READs after each RUN are sized by '
              'a stand-in monitor\'s records; on a unit they follow its answers.' % n[0])
        return 0
    link = UnitLink(a.port or os.environ.get('TESTOS_PORT'))
    try:
        s = Session(link, image, info, plan_data, blocks, sdir, out, meta, a.watch_hwerr,
                    a.allow_fault_reset, **kw)
        try:
            res = s.run(a.resume, a.skip_hung, a.first_block_only)
        except Stop as e:
            print(str(e), file=sys.stderr)
            return e.code
        if a.first_block_only:
            first_block_report(s, blocks, a.emu_records or os.path.join(
                BUILD, 'emu-master-p2-%s.tsv' % p))
        elif res:
            print('wrote', res)
        return 0
    finally:
        link.close()


def first_block_report(s, blocks, emu_path):
    recs = s.stored_records().get(0, [])
    rows = block_rows(blocks, 0, recs)
    emu_path = emu_path or os.path.join(BUILD, 'emu-master-p2-read.tsv')
    lines, diff, have = side_by_side(rows, emu_path)
    path = os.path.join(s.sdir, 'block-0.txt')
    with open(path, 'w') as f:
        f.write('\n'.join(lines) + '\n')
    print('block 0 (%s): %d rows, written beside the emulator\'s to %s' % (blocks[0][0], len(rows),
                                                                         path))
    if have:
        print('%d rows differ from %s:' % (diff, emu_path))
        print(lines[0])
        for line in lines[1:]:
            if line.endswith('DIFFERS'):
                print(line)
    else:
        print('no emulator record file at %s: run `sweep.py emu` for one' % emu_path)
    print('stopped after block 0. Check the rows by hand; run with --resume to carry on.')


def emu_session(a):
    """`sweep.py emu-session`: the same driver against emu-xy. emu-xy has no live serial
    channel, so the session is replayed: a stand-in monitor answers the driver to give the
    requests it would send, emu-xy runs them open loop, and the driver is run again against
    that run's cdc.log, each request checked against what the run sent and each reply taken
    from it. A RUN's return value decides how many records are read after it, so the first
    emulator run teaches the stand-in each block's count and a second run sends exactly the
    driver's requests."""
    p = getattr(a, 'pass_', None) or 'read'
    if p == 'read':
        info, image, blocks, plan_data = built()
        spec, kw, sfx = None, {}, ''
    else:
        spec = pass_spec(p, records=getattr(a, 'records', None),
                         clear=getattr(a, 'clear_status', False))
        info, image, blocks, plan_data = spec['info'], spec['image'], spec['blocks'], spec['plan']
        kw, sfx = dict(pass_=p, rows=spec['rows'], flags=spec['flags']), '-' + p
    run_dir = a.run_dir or os.path.join(BUILD, 'emu-session-run' + sfx)
    sdir = a.session or os.path.join(BUILD, 'emu-session' + sfx)
    out = a.out or os.path.join(BUILD, 'emu-master-p2-session%s.tsv' % sfx)
    meta = emu_meta(info, a.bootloader, a.testos, a.start, spec)
    runs = None
    for attempt in range(1, 5):
        guess_dir = os.path.join(BUILD, 'emu-session-guess')
        if os.path.exists(guess_dir):
            shutil.rmtree(guess_dir)
        g = Session(ChannelLink(FakeMonitor(runs=runs, allow=spec and spec['allow'])), image,
                    info, plan_data, blocks, guess_dir, os.path.join(guess_dir, 'out.tsv'), meta,
                    a.watch_hwerr, say=lambda *x: None, **kw)
        try:
            g.run()
        except Stop:
            pass
        pre, start = emu_prepare(a.bootloader, a.testos, run_dir, a.start, a.start_ms)
        out_dir = emu_run(run_dir, g.sent, pre, start, a.interp,
                          '%s, session pass %d' % (a.start, attempt))
        pairs = replies(os.path.join(out_dir, 'cdc.log'))
        if os.path.exists(sdir):
            shutil.rmtree(sdir)
        s = Session(ReplayLink(pairs, out_dir), image, info, plan_data, blocks, sdir, out, meta,
                    a.watch_hwerr, a.allow_fault_reset, say=lambda *x: None, **kw)
        try:
            res = s.run()
        except Mismatch as e:
            print('pass %d: %s; again with the run\'s counts' % (attempt, e))
        except Stop as e:
            print(str(e), file=sys.stderr)
            return e.code
        else:
            used = s.link.pos
            if used != len(pairs):
                sys.exit('the emulator run sent %d requests, the driver %d' % (len(pairs), used))
            print('pass %d: the driver\'s %d requests matched the emulator run\'s, every reply '
                  'checked' % (attempt, used))
            return 0 if res else 1
        runs = {}
        for req, rep in pairs:
            if req[0] == MON_RUN:
                blk = struct.unpack('<I', req[5:9])[0] & 0xFFFF
                runs[blk] = struct.unpack('<I', rep[1:5])[0] if rep and len(rep) == 5 else None
    sys.exit('the driver and the emulator run did not agree after 4 passes')


# --- Command line -------------------------------------------------------------------------

def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    ap.add_argument('cmd', choices=['plan', 'build', 'selftest', 'emu', 'decode', 'compare',
                                    'check-writes', 'unit', 'emu-session', 'mask',
                                    'read-faults', 'reset-values', 'mask-facts'])
    ap.add_argument('files', nargs='*')
    ap.add_argument('--core', choices=['master', 'slave'], default='master')
    ap.add_argument('--bootloader', help='emu: the bootloader LDR (waffle-boot.ldr)')
    ap.add_argument('--testos', help='emu: the test OS with its monitor (waffle-test-mon.ldr)')
    ap.add_argument('--out')
    ap.add_argument('--known', help='compare: the known differences (known.tsv)')
    ap.add_argument('--compact', action='store_true',
                    help='mask: write each run of equal 32-bit rows as one `a-b` row')
    ap.add_argument('--watch-hwerr', action='store_true',
                    help='emu: watch the SEC source 7 (the routine writes SCTL7 and SSTAT7)')
    ap.add_argument('--start-ms', type=float, help='emu: guest time of the first request')
    ap.add_argument('--no-presets', action='store_true',
                    help='emu, emu-session: the master\'s measured reset values off '
                         '(`[os] reset_values = false`), for sweep.py reset-values')
    ap.add_argument('--interp', action='store_true',
                    help='emu: the interpreter, not the translator')
    ap.add_argument('--run-dir', help='emu: where the run goes (default build/emu-run)')
    ap.add_argument('--start', choices=['ram-boot', 'os'], default='ram-boot',
                    help='emu: start the test OS from RAM through the boot menu, as at the unit '
                         '(default), or as the card\'s OS')
    ap.add_argument('--port', help='unit: the serial port (else TESTOS_PORT, else the first '
                                   '/dev/cu.usbmodem*, as testos_mon.py finds it)')
    ap.add_argument('--session', help='unit, emu-session: the session\'s directory (its log and '
                                      'raw records; default build/unit-session)')
    ap.add_argument('--resume', action='store_true',
                    help='unit: carry on the session after the last block it ran')
    ap.add_argument('--skip-hung', action='store_true',
                    help='unit: the pass again from the start, leaving out the blocks the '
                         'session\'s log has as hung')
    ap.add_argument('--first-block-only', action='store_true',
                    help='unit: block 0 only, printed beside the emulator\'s record file')
    ap.add_argument('--emu-records', help='unit --first-block-only: the emulator\'s record file '
                                          '(default build/emu-master-p2-read.tsv)')
    ap.add_argument('--allow-fault-reset', action='store_true',
                    help='unit: go on when the SEC would reset the unit on a bus error')
    ap.add_argument('--dry-run', action='store_true',
                    help='unit: print every frame it would send; open no device')
    ap.add_argument('--unit-label', help='unit: a name for the unit in the record file')
    ap.add_argument('--pass', dest='pass_', choices=PASSES, default='read',
                    help='plan, build, selftest, emu, unit, emu-session: the pass (default read)')
    ap.add_argument('--records', help='--pass dense: the record file whose one-word pages that '
                                      'read a value are read whole (default the fixture)')
    ap.add_argument('--clear-status', action='store_true',
                    help='--pass fault-status: before each case WRITE the clear list '
                         '(STATUS_CLEAR, printed first); off by default')
    ap.add_argument(OWNERS_GO, dest='owners_go', metavar='TIER',
                    help='unit --pass mask: the owner has said go for this tier (1) in this '
                         'session; without it the mask pass opens nothing')
    a = ap.parse_args()
    if a.clear_status and a.pass_ != 'fault-status':
        sys.exit('--clear-status is for --pass fault-status')
    if a.watch_hwerr and a.pass_ not in ('read', 'dense'):
        sys.exit('--watch-hwerr is for the read routine (--pass read or dense)')
    if a.no_presets:
        OS_KEYS.append('reset_values = false')
    if a.cmd in ('plan', 'build') and a.pass_ != 'read':
        for line in pass_lines(pass_spec(a.pass_, a.core, a.records, a.clear_status)):
            print(line)
    elif a.cmd == 'plan':
        plan(a.core)
    elif a.cmd == 'build':
        build(a.core)
    elif a.cmd == 'selftest':
        if a.pass_ == 'fault-status':
            ok = selftest_status()
        elif a.pass_ == 'mask':
            ok = selftest_mask()
        else:
            selftest()
        print('selftest: %s' % ('passed' if ok else 'FAILED'))
        sys.exit(0 if ok else 1)
    elif a.cmd == 'emu':
        if not a.bootloader or not a.testos:
            sys.exit('emu needs --bootloader and --testos')
        spec = None if a.pass_ == 'read' else pass_spec(a.pass_, a.core, a.records,
                                                         a.clear_status)
        emu(a.bootloader, a.testos, a.out, a.watch_hwerr, a.start_ms, a.interp, a.run_dir,
            a.start, spec)
    elif a.cmd == 'unit':
        if a.resume and a.skip_hung:
            sys.exit('--resume or --skip-hung, not both')
        sys.exit(unit(a))
    elif a.cmd == 'emu-session':
        if not a.bootloader or not a.testos:
            sys.exit('emu-session needs --bootloader and --testos')
        sys.exit(emu_session(a))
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
    elif a.cmd == 'mask':
        if len(a.files) != 1 or not a.out:
            sys.exit('mask needs one record file and --out')
        n = mask_records(a.files[0], a.out, compact=a.compact)
        print('%s: %d rows masked or skipped by reads.tsv' % (a.out, n))
    elif a.cmd == 'read-faults':
        if not a.files or not a.out:
            sys.exit('read-faults needs the unit\'s record files and --out')
        spans = write_read_faults(a.files, a.out)
        print('%s: %d ranges, %d bytes' % (a.out, len(spans), sum(e - s + 1 for s, e in spans)))
    elif a.cmd == 'reset-values':
        if len(a.files) != 2 or not a.out:
            sys.exit('reset-values needs the unit\'s and the emulator\'s record files and --out')
        vals = write_reset_values(a.files[0], a.files[1], a.out)
        print('%s: %d registers' % (a.out, len(vals)))
    elif a.cmd == 'mask-facts':
        if len(a.files) != 1:
            sys.exit('mask-facts needs a mask pass record file')
        sys.stdout.write(mask_facts_text(a.files[0]))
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
