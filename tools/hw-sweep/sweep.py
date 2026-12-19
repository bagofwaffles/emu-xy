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


def emu_meta(info, bootloader, testos, path):
    return dict(side='emu', core='master', point='p2-monitor', pass_='read',
                probe='%s v%d' % (info['sha'], VERSION),
                chain='first-stage=emu-xy waffle-boot=%s testos=%s start=%s'
                      % (sha16(bootloader), sha16(testos), path),
                emu_xy=git_commit())


def emu(bootloader, testos, out=None, watch=False, start_ms=None, interp=False, keep=None,
        path='ram-boot'):
    info = build()
    blocks = plan('master')
    with open(os.path.join(BUILD, 'plan-master.bin'), 'rb') as f:
        plan_data = f.read()
    run_dir = keep or os.path.join(BUILD, 'emu-run')
    pre, start = emu_prepare(bootloader, testos, run_dir, path, start_ms)
    # The script is sent open loop, so it reads a fixed number of records back. A run that
    # wrote more is run again reading them all: the run is deterministic, so the second one
    # writes the same records.
    bound = READ_RECORDS
    while True:
        out_dir = emu_run(run_dir, requests(info, plan_data, blocks, watch, bound), pre, start,
                          interp, path)
        words, _ = results_from(replies(os.path.join(out_dir, 'cdc.log')))
        n = words.get(RES_ADDR + 8)
        if n is None or n <= bound:
            break
        print('%d records, more than the %d read: once more' % (n, bound))
        bound = n
    out = out or os.path.join(BUILD, 'emu-master-p2-read.tsv')
    decode(out_dir, out, blocks=blocks, meta=emu_meta(info, bootloader, testos, path))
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
        lines += ['- %s %d %s: %s' % (known_name(a), w, k, reason)
                  for a, w, k, _, reason, _ in stale]
        lines.append('')
    return '\n'.join(lines) + '\n', not unlisted and not stale


# --- Fixtures -----------------------------------------------------------------------------

def mask_records(src, dst, reads_path=None):
    """Write `src` (a record file) to `dst` with reads.tsv's classes applied as a pass would
    apply them today: a row a `masked` range touches loses its value (`masked`, with `live` kept
    when the two reads differed), one a `skip` or `labelled` range touches becomes `skipped`.
    For a unit's file whose values must not be committed, and for re-masking a file recorded
    before a range was added. Returns the number of rows changed."""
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
            rows.append(line.split('\t'))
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
    with open(dst, 'w') as f:
        f.write('\n'.join(head + ['addr\twidth\tstep\tresult\tvalue\tclass']
                          + ['\t'.join(p) for p in rows]) + '\n')
    return changed


READ_FAULT = 'exc2e'            # what the unit's master answered a read of a hole with


def read_fault_ranges(records_path, regs=None):
    """The byte ranges [(start, end)] (both ends included) whose reads the unit's record file
    says fault with exception 0x2E: each faulting word of a page read word by word, and the
    whole 4 KiB page of a page read at one word only (a page no HRM register is on). Rows
    skipped or masked are not faults; neither is anything outside the pages the pass read."""
    _, rows = read_records(records_path)
    regs = regs if regs is not None else registers()
    populated = set(instance_pages(regs))
    per_page = {}
    for (a, _, _), _ in rows.items():
        per_page[a & ~0xFFF] = per_page.get(a & ~0xFFF, 0) + 1
    spans = []
    for (a, w, _), (res, _, _) in sorted(rows.items()):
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


def write_read_faults(records_path, out):
    hdr, _ = read_records(records_path)
    spans = read_fault_ranges(records_path)
    lines = ['# The master core\'s reads that fault on a unit: generated by tools/hw-sweep/sweep.py',
             '# read-faults from the read pass fixture; do not edit (docs/devices/measured.md).',
             '# Measured: %s, %s, %s; %s' % (hdr.get('side', '?'), hdr.get('core', '?'),
                                             hdr.get('point', '?'), hdr.get('chain', '?')),
             '# Byte ranges, both ends included: a read of any width touching one raises %s.'
             % READ_FAULT,
             'start\tend']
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
    5: "the block's marker did not fit in the results area"}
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
    `ops` lists the opcodes received, `log` the frames as cdc.log lines."""

    def __init__(self, regs=None, drop=(), corrupt=(), hang=None, fault_reset=False,
                 runs=None, note=None, deny=None, late=()):
        self.mem = bytearray(LOAD_END - BASE)
        self.regs = dict(regs or {})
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
        count = self.get(RES_ADDR + 8)
        if count + len(recs) > RES_MAX:
            return ERR_BASE + 4
        for i, (a, c, aux, st, v1, v2) in enumerate(recs):
            self.put(RES_ADDR + RES_HDR + 16 * (count + i), a, c << 16 | aux << 8 | st, v1, v2)
        self.put(RES_ADDR + 8, count + len(recs))
        return len(recs)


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
                 allow_fault_reset=False, echo=None, say=print, core='master'):
        self.link, self.image, self.info, self.plan_data = link, image, info, plan_data
        self.blocks, self.sdir, self.out, self.meta = blocks, sdir, out, meta
        self.watch, self.allow_fault_reset = watch, allow_fault_reset
        self.echo, self.say = echo, say
        self.core = core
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
        the one write the read pass cannot avoid with today's monitor."""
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
            a, _, ms = struct.unpack('<III', p[1:13])
            if a != self.info['entry'] or ms != RUN_MS:
                raise Stop('refused to RUN %08x for %d ms: only the routine at %08x'
                           % (a, ms, self.info['entry']))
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
        return {'format': SESSION_FORMAT, 'core': self.core,
                'probe': '%s v%d' % (self.info['sha'], VERSION),
                'plan': hashlib.sha256(self.plan_data).hexdigest()[:16],
                'blocks': len(self.blocks)}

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
        # records might not fit (every earlier block's are on disk already)
        first = self.count is None or self.count + probes_n + 1 > RES_MAX
        arg = i | (ARG_WATCH if self.watch else 0) | (ARG_EMPTY if first else 0)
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
        rows = rows_from(self.blocks, recs)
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


def unit(a):
    """`sweep.py unit`: the read pass on a unit, closed loop, or --dry-run."""
    info, image, blocks, plan_data = built()
    sdir = a.session or os.path.join(BUILD, 'unit-session')
    out = a.out or os.path.join(BUILD, 'unit-master-p2-read.tsv')
    meta = unit_meta(info, a.bootloader, a.testos, a.unit_label)
    if a.dry_run:
        # Nothing is opened: the replies come from the fake monitor, so the reads after each
        # RUN are sized by its made-up records, not by what a unit would return.
        import tempfile
        n = [0]

        def echo(what, payload):
            n[0] += 1
            print('%5d %-8s %s' % (n[0], what, frame(payload, n[0]).hex()))
        with tempfile.TemporaryDirectory() as d:
            s = Session(ChannelLink(FakeMonitor(), 'dry run'), image, info, plan_data, blocks,
                        os.path.join(d, 's'), os.path.join(d, 'out.tsv'), meta, a.watch_hwerr,
                        a.allow_fault_reset, echo=echo, say=lambda *x: None)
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
                    a.allow_fault_reset)
        try:
            res = s.run(a.resume, a.skip_hung, a.first_block_only)
        except Stop as e:
            print(str(e), file=sys.stderr)
            return e.code
        if a.first_block_only:
            first_block_report(s, blocks, a.emu_records)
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
    info, image, blocks, plan_data = built()
    run_dir = a.run_dir or os.path.join(BUILD, 'emu-session-run')
    sdir = a.session or os.path.join(BUILD, 'emu-session')
    out = a.out or os.path.join(BUILD, 'emu-master-p2-session.tsv')
    meta = emu_meta(info, a.bootloader, a.testos, a.start)
    runs = None
    for attempt in range(1, 5):
        guess_dir = os.path.join(BUILD, 'emu-session-guess')
        if os.path.exists(guess_dir):
            shutil.rmtree(guess_dir)
        g = Session(ChannelLink(FakeMonitor(runs=runs)), image, info, plan_data, blocks,
                    guess_dir, os.path.join(guess_dir, 'out.tsv'), meta, a.watch_hwerr,
                    say=lambda *x: None)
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
                    a.watch_hwerr, a.allow_fault_reset, say=lambda *x: None)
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
                                    'read-faults', 'reset-values'])
    ap.add_argument('files', nargs='*')
    ap.add_argument('--core', choices=['master', 'slave'], default='master')
    ap.add_argument('--bootloader', help='emu: the bootloader LDR (waffle-boot.ldr)')
    ap.add_argument('--testos', help='emu: the test OS with its monitor (waffle-test-mon.ldr)')
    ap.add_argument('--out')
    ap.add_argument('--known', help='compare: the known differences (known.tsv)')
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
    a = ap.parse_args()
    if a.no_presets:
        OS_KEYS.append('reset_values = false')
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
        n = mask_records(a.files[0], a.out)
        print('%s: %d rows masked or skipped by reads.tsv' % (a.out, n))
    elif a.cmd == 'read-faults':
        if len(a.files) != 1 or not a.out:
            sys.exit('read-faults needs the unit\'s record file and --out')
        spans = write_read_faults(a.files[0], a.out)
        print('%s: %d ranges, %d bytes' % (a.out, len(spans), sum(e - s + 1 for s, e in spans)))
    elif a.cmd == 'reset-values':
        if len(a.files) != 2 or not a.out:
            sys.exit('reset-values needs the unit\'s and the emulator\'s record files and --out')
        vals = write_reset_values(a.files[0], a.files[1], a.out)
        print('%s: %d registers' % (a.out, len(vals)))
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
