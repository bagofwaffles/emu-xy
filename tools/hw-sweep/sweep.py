#!/usr/bin/env python3
"""The hardware register sweep's driver (README.md beside it).

    sweep.py plan  [--core master]          the read pass's probes and blocks, build/plan-<core>.*
    sweep.py build                          assemble and link the read routine, build/sweep.bin
    sweep.py selftest                       run the routine on a small plan in emu-xy's `cost
                                            call` and check every record it writes
    sweep.py emu   --bootloader LDR --testos LDR [--start ram-boot|os] [--out FILE]
                   [--watch-hwerr] [--no-presets] [--repeat N]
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
                                            (a pass of the same core with --no-presets) read 0
                                            from storage (crates/bus/src/measured/
                                            reset_values.tsv, reset_values_slave.tsv)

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
MODES = {'fault-status': 1, 'mask': 2, 'mask-2': 2, 'mask-bits': 2}
# the mask pass's tiers: each its own pass name (plan, routine, session and record file)
MASK_PASSES = {'mask': '1', 'mask-2': '2'}
# the single-bit pass (mask-bits): tier 2's routine and list, a plan of one bit a write; it runs
# with the owner's go for tier 2. Its name is not a tier of `--pass mask --tier`.
MASK_PASSES['mask-bits'] = '2'
PASSES = ['read', 'dense', 'fault-status', 'mask', 'case-timer']   # case-*: CASE_TIERS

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
# The slave through the master's monitor: MON_BUS programs of bridge sessions, the shape of
# testos_mon.py's Monitor.session (s1, t header, w0, s0, w1, s1, r8, w0, s0) closed by c0; the
# slave's server answers PEEK, POKE and SRUN (waffle-boot's src/board/boot/slave.c, testos_row).
MON_BUS = 6
S_POKE, S_PEEK, S_SRUN = 0x0D, 0x0E, 0x10
S_NAMES = {S_POKE: 'POKE', S_PEEK: 'PEEK', S_SRUN: 'SRUN'}
RISE_US = 500000                # testos_mon.py's RISE_US: each wait for the ready line
SRUN_US = RUN_MS * 1000 + RISE_US   # an SRUN's wait for its reply (testos_mon.py slave_run)
# One session to a program, closed by c0: exactly the program of testos_mon.py's srd, swr, sload
# and srun, which have run against the slave of a unit (the timing suite's slave runs). Two
# sessions in one program with no c0 between them fail in emu-xy (the second sees no reply);
# testos_mon.py's peek_words batches five that way, but no record says it ran on a unit.
BUS_SESSIONS = 1
SESSION_OUT = 29                # mon_bus()'s output bytes for one session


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
    with open(os.path.join(BUILD, 'plan-%s.json' % core), 'w', newline='\n') as f:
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
    """The read pass's routine, build/sweep.bin (build/sweep-slave.bin for the slave: its
    never-read table from reads.tsv's rows for the slave)."""
    with open(os.path.join(HERE, 'sweep.S')) as f:
        src = preprocess(f.read(), core)
    return assemble(src, 'sweep' if core == 'master' else 'sweep-' + core, '_sweep_entry', core)


def assemble(src, stem, entry, core):
    """Assemble and link `src` at BASE into build/<stem>.bin; its build/<stem>.json."""
    tc = toolchain()
    os.makedirs(BUILD, exist_ok=True)
    s = os.path.join(BUILD, stem + '.s')
    with open(s, 'w', newline='\n') as f:
        f.write(src)
    ld = os.path.join(BUILD, stem + '.ld')
    with open(ld, 'w', newline='\n') as f:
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
    with open(os.path.join(BUILD, stem + '.json'), 'w', newline='\n') as f:
        json.dump(info, f, indent=1)
    print('build/%s.bin: %d bytes, entry %#x, sha256 %s'
          % (stem, len(data), info['entry'], info['sha']))
    return info


# --- Slave bridge sessions ---------------------------------------------------------------

def bus_program(sessions):
    """A MON_BUS program (without its opcode) of slave sessions [(cmd, arg0, arg1, reply_us)]:
    each one testos_mon.py's Monitor.session without its closing c0, then one c0."""
    if not 1 <= len(sessions) <= BUS_SESSIONS:
        raise ValueError('1 to %d sessions to a program' % BUS_SESSIONS)
    out = bytearray()
    for cmd, a0, a1, reply_us in sessions:
        hdr = struct.pack('<BBHII', cmd, 0, 0, a0, a1)
        out += (b's\x01' + b't' + bytes([len(hdr)]) + hdr + b'w\x00' + struct.pack('<I', RISE_US)
                + b's\x00' + b'w\x01' + struct.pack('<I', reply_us) + b's\x01' + b'r\x08'
                + b'w\x00' + struct.pack('<I', RISE_US) + b's\x00')
    return bytes(out + b'c\x00')


def bus_sessions(program):
    """The sessions of a program bus_program made, [(cmd, arg0, arg1, reply_us)]; ValueError for
    anything else (another step, another order, a raw SPI0 set-up by T or R, another wait)."""
    out, i, n = [], 0, len(program)
    while i < n - 2:
        if program[i:i + 4] != b's\x01t\x0c':
            raise ValueError('not a session at byte %d' % i)
        cmd, slot, length, a0, a1 = struct.unpack_from('<BBHII', program, i + 4)
        tail = (b'w\x00' + struct.pack('<I', RISE_US) + b's\x00w\x01')
        if slot or length or cmd not in S_NAMES or program[i + 16:i + 26] != tail:
            raise ValueError('not a session at byte %d' % i)
        reply_us = struct.unpack_from('<I', program, i + 26)[0]
        if program[i + 30:i + 42] != (b's\x01r\x08w\x00' + struct.pack('<I', RISE_US)
                                      + b's\x00'):
            raise ValueError('not a session at byte %d' % i)
        out.append((cmd, a0, a1, reply_us))
        i += 42
    if i != n - 2 or program[i:] != b'c\x00' or not 1 <= len(out) <= BUS_SESSIONS:
        raise ValueError('not a program of slave sessions')
    return out


def bus_replies(out, n):
    """[(answered, word 0, word 1)] of mon_bus()'s output for a program of n sessions:
    answered when every step of the session went through (the request's rise, the reply's fall
    and the last rise of the ready line) and the c0 at the end ran."""
    res = []
    whole = len(out) == SESSION_OUT * n + 1 and out[-1] == 1
    for k in range(n):
        r = out[SESSION_OUT * k:SESSION_OUT * (k + 1)]
        if len(r) < SESSION_OUT:
            res.append((False, None, None))
            continue
        ok = whole and all(r[j] == 1 for j in (0, 1, 2, 7, 8, 13, 14, 23, 28))
        w0, w1 = struct.unpack_from('<II', r, 15)
        res.append((ok, w0, w1))
    return res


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
          'last': 50_000_000, 'peek': 5_000_000, 'poke': 5_000_000, 'srun': 50_000_000}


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
STRICT_KEYS = []                # the board's [strict] keys (--reference-compatible, --gp-timer-hardware,
                                # --dma-stat-hardware)


def current_setting():
    """The setting the emulator runs under: `reference-compatible` with the board's `[strict]
    hardware_true = false` (--reference-compatible), else `hardware-true`, emu-xy's default."""
    return 'reference-compatible' if 'hardware_true = false' in STRICT_KEYS else 'hardware-true'


def board_file(bootloader, testos, limit_ns, interp=False, run_keys=(), cpu=None):
    """The emulator's board: emu-xy's first stage and `bootloader` in the built flash, the test
    OS monitor as the card's OS too (what a normal start would boot), a USB host, the S-06 check
    byte, and the MMR audit that says what served each read."""
    lines = ['# hw-sweep read pass (tools/hw-sweep/sweep.py emu)', '[images]',
             'bootloader = "%s"' % bootloader, '[os]', 'crc = "s06"', 'os = "%s"' % testos,
             'stall_ms = %d' % (limit_ns // 1_000_000 + 1000)] + OS_KEYS + (
                 ['[strict]'] + STRICT_KEYS if STRICT_KEYS else []) + ['[usb]', 'host = true',
             '[io]', 'mmr_audit = true', '[run]', 'limit_ns = %d' % limit_ns] + list(run_keys)
    if not interp:
        lines += ['[cpu]', 'tier = "%s"' % (cpu or 'translator')]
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


def emu_run(run_dir, reqs, pre, start, interp=False, label='', run_keys=(), cpu=None):
    """Run emu-xy on `reqs` sent open loop from `start`; the run's output directory."""
    text, end = script(reqs, start, pre)
    with open(os.path.join(run_dir, 'script.txt'), 'w', newline='\n') as f:
        f.write(text)
    with open(os.path.join(run_dir, 'board.toml'), 'w', newline='\n') as f:
        f.write(board_file('bootloader.ldr', 'testos.ldr', end + 200_000_000, interp, run_keys,
                           cpu))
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
    if STRICT_KEYS:
        meta['strict'] = ' '.join(k.replace(' ', '') for k in STRICT_KEYS)
    meta['setting'] = current_setting()
    return with_pass(meta, spec)


def with_pass(meta, spec):
    """A pass other than the read pass names itself and its plan in the header."""
    if spec and spec['name'] != 'read':
        meta['pass_'] = spec['name']
        meta['plan'] = '%s %s%s' % (spec['name'], spec['plan_hash'],
                                    ' clear' if spec.get('clear') else '')
    return meta


def emu(bootloader, testos, out=None, watch=False, start_ms=None, interp=False, keep=None,
        path='ram-boot', spec=None, cpu=None, repeat=1):
    """A pass in emu-xy, open loop; the read pass when `spec` is None. A case pass runs with
    CASE_RUN_KEYS and on the `cpu` tier (translator, or timed for its `time` rules). `repeat`:
    the pass's requests that many times in one boot, with no restart between (the routine and
    the plan loaded again, every block run again, the results read back again), and the last
    run recorded: what a unit gives when a pass is run again in the same session."""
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
    run_keys = CASE_RUN_KEYS if name in CASE_TIERS else ()
    pre, start = emu_prepare(bootloader, testos, run_dir, path, start_ms)
    # The script is sent open loop, so it reads a fixed number of records back. A run that
    # wrote more is run again reading them all: the run is deterministic, so the second one
    # writes the same records.
    bound = READ_RECORDS
    while True:
        reqs = requests(info, plan_data, blocks, watch, bound, image, flags)
        reqs = reqs + reqs[1:] * (repeat - 1)
        out_dir = emu_run(run_dir, reqs, pre, start, interp, path, run_keys, cpu)
        words, _ = results_from(replies(os.path.join(out_dir, 'cdc.log')))
        n = words.get(RES_ADDR + 8)
        if n is None or n <= bound:
            break
        print('%d records, more than the %d read: once more' % (n, bound))
        bound = n
    out = out or os.path.join(BUILD, 'emu-master-p2-%s.tsv' % name)
    meta = emu_meta(info, bootloader, testos, path, spec)
    if name in CASE_TIERS:
        meta['cpu'] = 'interp' if interp else cpu or 'translator'
        meta['run'] = ' '.join(k.replace(' ', '') for k in run_keys)
    decode(out_dir, out, blocks=blocks, meta=meta, rows=rows)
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


def served(out_dir, core='master'):
    """{addr: (served_by, backing reads)} of the run's mmr_master.tsv, or mmr_slave.tsv for the
    slave (the MMR audit, counted over the whole run from the OS's start: the boot chain's
    accesses and the routine's)."""
    p = os.path.join(out_dir, 'mmr_%s.tsv' % core)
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
               ('emu-xy', 'emu_xy'), ('cpu', 'cpu'), ('run', 'run'), ('strict', 'strict'),
               ('setting', 'setting')]


def write_records(path, meta, rows):
    lines = ['# hw-sweep %d' % FORMAT]
    for k, m in HEADER_KEYS:
        if meta.get(m):
            lines.append('# %s %s' % (k, meta[m]))
    lines.append('addr\twidth\tstep\tresult\tvalue\tclass')
    for a, n, step, res, val, cls in rows:
        lines.append('%08x\t%d\t%s\t%s\t%s\t%s' % (a, 8 * n, step, res, val, ','.join(cls) or '-'))
    with open(path, 'w', newline='\n') as f:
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


def add_emu_classes(rows, out_dir, core='master'):
    """Each row's `emu=` class from the run's MMR audit of `core` (none when it has no audit)."""
    by = served(out_dir, core)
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
    hardware error bit was set after the sequence. A register in a range reads.tsv masks has its
    saved and restored values hidden (`mask_hide`)."""
    per = block_records(recs)
    rows = []
    hidden = ranges(os.path.join(HERE, 'reads.tsv'), 'master')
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
    return [mask_hide(hidden, r) for r in rows]


MASK_HIDDEN_STEPS = ('save', 'restore')


def mask_hide(cls_ranges, row):
    """A mask pass's row (addr, nbytes, step, result, value, classes) with reads.tsv's `masked`
    class applied: the saved and restored values are what the register held (in the CAN
    mailboxes, RAM's power-on contents, which can identify a chip), so they lose their value;
    the ones and zeros read-backs are the pattern through the register's writable bits and
    stay, so the writable mask survives the masking."""
    a, n, step, res, val, cls = row
    c, _ = read_class(cls_ranges, a, n)
    if c != 'masked' or step not in MASK_HIDDEN_STEPS or res != 'ok':
        return row
    return (a, n, step, 'masked', '-', [x for x in cls if x != 'live'] + ['reason=masked'])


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
        if None not in (o, z, pat):
            m = (1 << w) - 1
            f.update(writable=o & ~z & pat & m, ones_differ=(o ^ pat) & m, zeros_differ=z & m,
                     stuck1=o & z & m)
            if s is not None:       # hidden by the mask (mask_hide): no candidates from it
                f.update(w1c=s & ~o & pat & m, w1s=~s & o & z & pat & m)
        out[a] = f
    return out


def mask_facts_text(path):
    """A table of a mask record file's derived facts."""
    hdr, rows = read_records(path)
    if hdr.get('pass') == 'mask-bits':
        return bits_facts_text(rows)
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


# --- The single-bit pass (mask-bits) ---------------------------------------------------------
#
# Tier 2 left six registers with bits kept that the HRM's field tables do not explain
# (known-mask-2.tsv): which bit is real storage, and whether a bit read back is that bit or
# another, shows only when each is written alone. The pass is the mask routine (passes.S MODE
# 2) built with tier 2's whole list, so its binary is the same as mask-2's; its plan writes one
# register a block, one bit an entry (save, the bit, 0, the saved value back), never a kept-clear
# bit. It runs with the owner's go for tier 2.

BITS_REGS = [(0x2004D028, 'SPORT0_CTL2_A: bits 2:0 kept, the HRM has 1:0'),
             (0x2004D0A8, 'SPORT0_CTL2_B: bits 2:0 kept, the HRM has 1:0'),
             (0x2006304C, 'EPPI0_CTL2: bits 1:0 kept, the HRM has bit 1'),
             (0x20070000, 'CNT0_CFG: 0001bffe kept, reserved bits among them'),
             (0x20070004, 'CNT0_IMSK: bits 14:0 kept, the HRM has 10:0'),
             (0x20070010, 'CNT0_DEBNCE: 0000801f kept, the HRM has 4:0')]


def bits_plan(allow, regs=None):
    """The single-bit pass's blocks (one a register of BITS_REGS) and plan image: for each bit
    the tier's row does not keep clear an entry writing that bit alone. `allow` is tier 2's
    list (mask_registers); a register not on it stops here."""
    by = {a: (n, i, k) for a, n, i, _, k in allow}
    groups = []
    for a, why in (regs or BITS_REGS):
        if a not in by:
            sys.exit('mask-bits: %08x is not on tier 2\'s list' % a)
        name, _, keep = by[a]
        groups.append((name, [(a, 4, None, {'name': name, 'pattern': 1 << b, 'keep': keep,
                                             'bit': b, 'reason': why})
                              for b in range(32) if not keep >> b & 1]))
    n = sum(len(lst) for _, lst in groups)
    data = struct.pack('<5I', PLAN2_MAGIC, VERSION, MODES['mask-bits'], len(groups), n)
    first = 0
    for _, lst in groups:
        data += struct.pack('<2I', first, len(lst))
        first += len(lst)
    for _, lst in groups:
        data += b''.join(struct.pack('<3I', a, 4, r['pattern']) for a, _, _, r in lst)
    if len(data) > PLAN_MAX:
        sys.exit('the plan is %d bytes, over its %d' % (len(data), PLAN_MAX))
    return [('bits %s' % name, lst) for name, lst in groups], data


def bits_rows(blocks, recs):
    """mask_rows' rows with each step named for its bit (`b05.save`, `b05.ones`, `b05.zeros`,
    `b05.restore`): one register is written once a bit, so the step tells the rows apart."""
    rows = mask_rows(blocks, recs)
    entries = [r for _, lst in blocks for _, _, _, r in lst]
    out, k = [], -1
    for a, n, step, res, val, cls in rows:
        if step == 'save':
            k += 1
        out.append((a, n, 'b%02d.%s' % (entries[k]['bit'], step), res, val, cls))
    return out


def bits_facts(rows):
    """{addr: {bit: facts}} of a single-bit pass's rows: per bit `held` (the bit read back set
    after it was written alone), `others` (other bits the read-back showed that the saved value
    did not have), `zeros` (the read-back after writing 0), `restored`."""
    out = {}
    for (a, w, step), (res, val, cls) in rows.items():
        b, _, st = step.partition('.')
        if not b.startswith('b') or not st:
            continue
        f = out.setdefault(a, {}).setdefault(int(b[1:]), {})
        f[st] = int(val, 16) if res == 'ok' else None
        if st == 'restore':
            f['restored'] = 'restore=held' in cls
        if st == 'save':
            f['result'] = res
    for a, bits in out.items():
        for b, f in bits.items():
            o, s = f.get('ones'), f.get('save')
            f['held'] = None if o is None else bool(o >> b & 1)
            f['others'] = None if o is None or s is None else o & ~(1 << b) & ~s & 0xFFFFFFFF
    return out


def bits_facts_text(rows):
    """A table of a single-bit pass's facts: per register the bits that held alone, then per bit
    whose read-back showed another bit, or did not restore, a line."""
    facts = bits_facts(rows)
    lines = ['%-8s %-8s %-8s %s' % ('addr', 'written', 'held', 'notes')]
    for a in sorted(facts):
        bits = facts[a]
        wrote = held = 0
        notes = []
        for b in sorted(bits):
            f = bits[b]
            wrote |= 1 << b
            if f.get('held'):
                held |= 1 << b
            if f.get('others'):
                notes.append('bit %d also set %08x' % (b, f['others']))
            if f.get('zeros'):
                notes.append('bit %d: 0 read back %08x' % (b, f['zeros']))
            if not f.get('restored'):
                notes.append('bit %d NOT restored (%s)' % (b, f.get('result', '?')))
        lines.append('%08x %08x %08x %s' % (a, wrote, held, '; '.join(notes) or '-'))
    return '\n'.join(lines) + '\n'


def bits_lines(spec):
    """What the single-bit pass writes, printed before anything is opened."""
    out = ['tier 2 of writes.tsv: the routine is mask-2\'s (the same list of %d registers, the '
           'same binary); it refuses any other address and any kept-clear bit' % len(spec['allow']),
           'the plan WRITES only these %d registers, one bit at a time (save, the bit alone, 0, '
           'the saved value back and read back):' % len(spec['blocks'])]
    for _, lst in spec['blocks']:
        a, _, _, r = lst[0]
        bits = 0
        for _, _, _, x in lst:
            bits |= x['pattern']
        out.append('  %08x %-16s bits %08x, %d writes of one bit (keeps %08x clear)  %s'
                   % (a, r['name'], bits, len(lst), r['keep'], r['reason']))
    return out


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
    if name in MASK_PASSES:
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


def pass_spec(name, core='master', records=None, clear=False, only=None):
    """Everything a pass needs, built now: {name, info, image, blocks, plan, rows, flags,
    plan_hash, allow}. `read` is the read pass as `built()` makes it; `dense` the read routine
    with the dense plan (`records`: the record file whose single probes choose the pages, the
    fixture by default); `fault-status` and `mask` the second routine with their plans."""
    allow = None
    if name in CASE_TIERS:
        return case_spec(name, core, armed=True, only=only)  # the emulator runs every case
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
        elif name in MASK_PASSES:
            allow = mask_registers(core, tier=MASK_PASSES[name])
            info = build_pass(name, core, allow=allow)
            blocks, plan_data = bits_plan(allow) if name == 'mask-bits' else mask_plan(allow)
            rows = bits_rows if name == 'mask-bits' else mask_rows
        else:
            sys.exit('no pass %s' % name)
        with open(os.path.join(BUILD, info_stem(name) + '.bin'), 'rb') as f:
            image = f.read()
        stem = os.path.join(BUILD, 'plan-%s-%s' % (core, name))
        with open(stem + '.bin', 'wb') as f:
            f.write(plan_data)
        with open(stem + '.json', 'w', newline='\n') as f:
            json.dump([[n, [[a, k, c, (r or {}).get('reason') or (r or {}).get('name')]
                            for a, k, c, r in lst]] for n, lst in blocks], f)
        print('build/plan-%s-%s.bin: %d blocks, %d entries, %d bytes'
              % (core, name, len(blocks), sum(len(lst) for _, lst in blocks), len(plan_data)))
    flags = (ARG_CLEAR if name == 'fault-status' and clear else 0) | \
            (ARG_ARMED if name in MASK_PASSES else 0)
    return dict(name=name, info=info, image=image, blocks=blocks, plan=plan_data, rows=rows,
                flags=flags, plan_hash=hashlib.sha256(plan_data).hexdigest()[:16], allow=allow,
                clear=clear)


def info_stem(name):
    if name in CASE_TIERS:
        return 'cases-' + name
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
    elif name == 'mask-bits':
        out += bits_lines(spec)
    elif name in MASK_PASSES:
        out.append('tier %s of writes.tsv' % MASK_PASSES[name])
        out.append('the routine WRITES each of these %d registers (all ones but the kept-clear '
                   'bits, then 0, then the saved value), and refuses any other address:'
                   % len(spec['allow']))
        out += ['  %08x %-24s %-7s ones %08x%s' % (a, n, i, p, ' (keeps %08x clear)' % k if k
                                                    else '')
                for a, n, i, p, k in spec['allow']]
    return out


# --- Behaviour cases ------------------------------------------------------------------------
#
# A case is a short list of operations on one device, written as text (cases/<device>.case),
# compiled here into plan words that the case routine (cases.S) interprets on the unit and in
# emu-xy. Each tier names the cases' file, the timers it may run, the pin each timer drives
# (checked by the routine before every case), the address ranges the routine may read and its
# bounds. The writes come from writes.tsv's `case` rows of the tier (deny by default; a deny
# row wins), with the kept-clear and kept-set bits each written value must have; the routine is
# built with them compiled in and checks every write itself.

CASE_MAGIC = 0x33535748         # "HWS3"
CASE_MODE = 3
# Record statuses of the case routine (beside ST_OK, ST_EXC, ST_REFUSED, ST_RFAIL, ST_BLOCK).
ST_TIMEOUT, ST_CHECK, ST_ABORT, ST_PIN, ST_STOP, ST_RESTORE, ST_SAVED, ST_WROTE = \
    10, 11, 12, 13, 14, 15, 16, 17
CASE_RESULTS = {ST_OK: 'ok', ST_TIMEOUT: 'timeout', ST_CHECK: 'check-failed', ST_SAVED: 'saved',
                ST_WROTE: 'wrote'}
# Why a case was aborted (the abort record's aux and the marker's value).
A_EXC, A_REFUSED, A_READ, A_TIMEOUT, A_CHECK, A_CLI, A_CASE, A_BADOP, A_FULL = range(1, 10)
ABORTS = {0: 'none', A_EXC: 'exception', A_REFUSED: 'write-refused', A_READ: 'read-refused',
          A_TIMEOUT: 'poll-timeout', A_CHECK: 'check-failed', A_CLI: 'interrupts-off-bound',
          A_CASE: 'case-bound', A_BADOP: 'bad-op', A_FULL: 'results-full'}
# Why a write was refused (the abort's value).
RF_ARMED, RF_LIST, RF_CLEAR, RF_SET, RF_DENY, RF_SAVE, RF_GUARD = range(1, 8)
REFUSALS = {RF_ARMED: 'the run is not armed', RF_LIST: 'not on the routine\'s allow list',
            RF_CLEAR: 'sets a kept-clear bit', RF_SET: 'clears a kept-set bit',
            RF_DENY: 'on the never-read list', RF_SAVE: 'not a register the routine keeps',
            RF_GUARD: 'a start with a guarded word out of its bounds'}
RS_VALUE = 0x10                 # a restore's aux: the read-back differs (else the abort code)
PIN_STEP, STOP_STEP, RESTORE_STEP = 0xFFFD, 0xFFFE, 0xFFFF
KIND_ACTION, KIND_STATE, KIND_W1C = 0, 1, 2
CASE_OPS = {'rd': (1, 1), 'wr': (2, 2), 'sample': (3, 3), 'poll': (4, 4), 'wait': (5, 1),
            'stamp': (6, 0), 'cli': (7, 1), 'sti': (8, 0), 'loop': (9, 1), 'next': (10, 0),
            'check': (11, 3), 'save': (12, 1), 'end': (13, 0),
            # the tiers with a scratch window only (CASE_TIERS `fill`, `flush`): their builds
            # carry the two ops; the other tiers' routines end their table at END (OP_MAX 13)
            'fill': (14, 4), 'flush': (15, 2)}
OP_NAMES = {v[0]: k for k, v in CASE_OPS.items()}
OP_MAX_BASE = 13
CASE_ERRORS = {
    7: 'the case writes and the run is not armed: the routine did nothing',
    9: 'the case\'s timer is not in the routine\'s pin table: refused, nothing written',
    10: 'the timer\'s pin is given to a peripheral (its PORT_FER bit is set): refused, nothing '
        'written. Stop: the pin map is not what the cases assume',
    11: 'a timer is running, or another timer has a broadcast enable in its CFG (case-coretimer: '
        'or IVG6 is unmasked, or the core timer is enabled): refused, nothing written',
    12: 'a pre-flight read faulted or was refused: nothing written'}
CASE_READ_COST = 47             # core cycles of a system MMR read on the unit (timing suite)
TIMER0 = 0x20043000


def tmr(n, reg):
    """Timer n's CFG, CNT, PER, WID or DLY."""
    return TIMER0 + 0x60 + 0x20 * n + ['CFG', 'CNT', 'PER', 'WID', 'DLY'].index(reg) * 4


# The tiers. `kinds`: per register name, what the routine does with it at the end of an armed
# case: KIND_STATE kept and written back, read back under `vmask`; KIND_W1C a latch whose timer
# bit is acknowledged; KIND_ACTION nothing (the stop covers it). `saves`: the register a case
# must `save` before writing this one (the compiler's check that its restore is not missing).
# PER, WID and DLY are written back but not read back: on the hardware a write to a stopped
# PWMOUT timer goes to the buffer and a read returns the active value (HRM p. 932, Table 21-6),
# so after a case that ran the timer the restored value is only seen at the next start.
CASE_TIERS = {
    'case-timer': dict(
        file='cases/timer.case', device='TIMER0', timers=(7,),
        # timer: (pin, PORT_FER, its bit, PORT_MUX, its field): the data sheet's TM0_TMR7 site,
        # PA_04 (design addendum); the routine refuses the case while that FER bit reads 1
        pins={7: ('PA_04', 0x20040000, 1 << 4, 0x20040030, 3 << 8)},
        reads=[(0x20043000, 0x200431FF, 'TIMER0: every register of the block, read-only status '
                                        'included'),
               (0x20040000, 0x2004017F, 'PORTA-C: FER, MUX and the pin registers (reads only)'),
               (0x20046000, 0x2004600B, 'WDOG0 CTL, CNT, STAT: the clock cross-check'),
               (0x200017F4, 0x200017F7, 'TRU0_GCTL: the trigger unit is off'),
               (0x20004010, 0x20004013, 'SEC0_FCTL'),
               (0x20004888, 0x2000489F, 'SEC0 SCTL and SSTAT 17 to 19: timer 7\'s sources')],
        cli_cap=800_000,            # 2 ms at 400 MHz: interrupts off at most this long
        case_cap=20_000_000,        # 50 ms: one case, well under the monitor's 2 s watchdog
        stop_reads=64,
        kinds={'TIMER0_RUN_SET': (KIND_ACTION, 0, None),
               'TIMER0_RUN_CLR': (KIND_ACTION, 0, None),
               'TIMER0_STOP_CFG': (KIND_STATE, 0xFF, 'TIMER0_STOP_CFG'),
               'TIMER0_STOP_CFG_SET': (KIND_ACTION, 0, 'TIMER0_STOP_CFG'),
               'TIMER0_STOP_CFG_CLR': (KIND_ACTION, 0, 'TIMER0_STOP_CFG'),
               'TIMER0_DATA_IMSK': (KIND_STATE, 0xFF, 'TIMER0_DATA_IMSK'),
               'TIMER0_STAT_IMSK': (KIND_STATE, 0xFF, 'TIMER0_STAT_IMSK'),
               'TIMER0_DATA_ILAT': (KIND_W1C, 0x80, None),
               'TIMER0_STAT_ILAT': (KIND_W1C, 0x80, None),
               'TIMER0_BCAST_PER': (KIND_STATE, 0xFFFFFFFF, 'TIMER0_BCAST_PER'),
               'TIMER0_BCAST_WID': (KIND_STATE, 0xFFFFFFFF, 'TIMER0_BCAST_WID'),
               'TIMER0_BCAST_DLY': (KIND_STATE, 0xFFFFFFFF, 'TIMER0_BCAST_DLY'),
               'TMR7_CFG': (KIND_STATE, 0x1FFFF, 'TMR7_CFG'),
               'TMR7_PER': (KIND_STATE, 0, 'TMR7_PER'), 'TMR7_WID': (KIND_STATE, 0, 'TMR7_WID'),
               'TMR7_DLY': (KIND_STATE, 0, 'TMR7_DLY')},
        # CFG.TMODE values a case may write (host check): IDLE 0, continuous PWMOUT 12, single
        # pulse 13 (Table 21-36); no input mode, which would wait on a pin
        tmodes=(0, 12, 13))}


def timer_kinds(n):
    """CASE_TIERS kinds for a tier of one timer `n` without the broadcast registers: how the
    routine puts back each register writes.tsv's rows of the tier may name."""
    bit = 1 << n
    k = {'TIMER0_RUN_SET': (KIND_ACTION, 0, None), 'TIMER0_RUN_CLR': (KIND_ACTION, 0, None),
         'TIMER0_STOP_CFG': (KIND_STATE, 0xFF, 'TIMER0_STOP_CFG'),
         'TIMER0_STOP_CFG_SET': (KIND_ACTION, 0, 'TIMER0_STOP_CFG'),
         'TIMER0_STOP_CFG_CLR': (KIND_ACTION, 0, 'TIMER0_STOP_CFG'),
         'TIMER0_DATA_IMSK': (KIND_STATE, 0xFF, 'TIMER0_DATA_IMSK'),
         'TIMER0_STAT_IMSK': (KIND_STATE, 0xFF, 'TIMER0_STAT_IMSK'),
         'TIMER0_DATA_ILAT': (KIND_W1C, bit, None), 'TIMER0_STAT_ILAT': (KIND_W1C, bit, None)}
    t = 'TMR%d_' % n
    k[t + 'CFG'] = (KIND_STATE, 0x1FFFF, t + 'CFG')
    for r in ('PER', 'WID', 'DLY'):
        k[t + r] = (KIND_STATE, 0, t + r)
    return k


# The second set of timer cases (cases/timer2.case, README "Timer cases, second set"): timer 7
# again, its own tier, rows and routine build, so case-timer's routine, plan and fixture stay as
# they are. The same pin, reads and bounds as case-timer; no broadcast register on its list.
CASE_TIERS['case-timer2'] = dict(
    CASE_TIERS['case-timer'], file='cases/timer2.case', kinds=timer_kinds(7))
# The core cases on one other timer (cases/timer6.case): timer 6, whose pin PA_11 is on the
# master neither a function pin (PORTA_FER bit 11 0) nor a GPIO output or input (PORTA_DIR and
# PORTA_INEN bit 11 0 in the read pass's fixture); waffle-boot names PA11 only as the OP-1F's
# panel D/C line. The OS on the slave programs timer 6 (README). OUTDIS forced, the pin check
# before every case, as for timer 7.
CASE_TIERS['case-timer6'] = dict(
    CASE_TIERS['case-timer'], file='cases/timer6.case', timers=(6,),
    pins={6: ('PA_11', 0x20040000, 1 << 11, 0x20040030, 3 << 22)}, kinds=timer_kinds(6),
    reads=CASE_TIERS['case-timer']['reads'][:-1] + [
        (0x20004880, 0x2000489F, 'SEC0 SCTL and SSTAT 16 to 19: the timer sources around '
                                 'timer 6')])
# The core timer (cases/coretimer.case): TCNTL, TPERIOD, TSCALE, TCOUNT and its latch ILAT bit 6
# (IVTMR). The test OS never starts it (its TCNTL reads 0 in the read pass's fixture) and leaves
# IVG6 masked (IMASK 881f, EVT6 its fault entry), so the timer's interrupt is never taken: every
# case checks IMASK bit 6 clear before its first write (`first_check`), and the restore puts
# TCNTL back to 0 (stopped, low power) and acknowledges ILAT bit 6. writes.tsv denies the core
# MMRs to every pass; this tier alone lifts that deny row for its own five rows (`deny_lifted`).
# The case routine's timer is 6: its V_TBIT, 0x40, is IVTMR's ILAT bit, which the restore
# acknowledges, and the stop the routine ends every case with stops GP timer 6 (not running);
# timer 6's pin PA_11 is checked as in case-timer6.
CORE_TIMER = {'TCNTL': 0x1FC03000, 'TPERIOD': 0x1FC03004, 'TSCALE': 0x1FC03008,
              'TCOUNT': 0x1FC0300C, 'IMASK': 0x1FC02104, 'IPEND': 0x1FC02108, 'ILAT': 0x1FC0210C}
CASE_TIERS['case-coretimer'] = dict(
    CASE_TIERS['case-timer6'], file='cases/coretimer.case',
    reads=[(0x20043000, 0x200431FF, 'TIMER0: the routine\'s pre-checks and its stop'),
           (0x20040000, 0x2004017F, 'PORTA-C: the pin check'),
           (0x1FC02104, 0x1FC0210F, 'IMASK, IPEND, ILAT'),
           (0x1FC03000, 0x1FC0300F, 'the core timer: TCNTL, TPERIOD, TSCALE, TCOUNT')],
    kinds={'TIMER0_RUN_CLR': (KIND_ACTION, 0, None),
           'TIMER0_STOP_CFG': (KIND_STATE, 0xFF, 'TIMER0_STOP_CFG'),
           'TIMER0_STOP_CFG_SET': (KIND_ACTION, 0, 'TIMER0_STOP_CFG'),
           'TCNTL': (KIND_STATE, 0x7, 'TCNTL'),        # INT (bit 3, sticky) not compared
           'TPERIOD': (KIND_STATE, 0xFFFFFFFF, 'TPERIOD'),
           'TSCALE': (KIND_STATE, 0xFF, 'TSCALE'),
           'TCOUNT': (KIND_STATE, 0, 'TCOUNT'),        # it counts: written back, not compared
           'ILAT': (KIND_W1C, 0x40, None)},
    deny_lifted={0x1FC00000: 'the core timer\'s four registers and ILAT bit 6 only'},
    precheck=[(0x1FC02104, 0x40), (0x1FC03000, 0x2)],      # IVG6 masked, the core timer off
    first_check=(0x1FC02104, 0x40, 0))


# Memory DMA stream 0 (cases/mdma0.case, README "MDMA0 memory to memory"): DMA16 (the source,
# memory read) and DMA17 (the destination, memory write), which the test OS leaves alone (its
# display takes MDMA2, its CRC MDMA1). Every byte either channel may touch is in the top 128 KiB
# of the monitor's load region, above the results area: the source window, the destination
# window, and four descriptor sets. Masks bound each address and count register so that no
# start address plus extent leaves its window (README), and a start of either channel (a CFG
# write with EN set) is refused by the routine itself unless every guarded word (both channels'
# address, count and pointer registers and every descriptor word) holds a value of its masks, the
# counts nonzero (`guard`). One exception (`guard_running`): the other channel's DSCPTR_CUR, while
# that channel is enabled, need only point inside the descriptor sets (89ff0000-89ff00fc, word
# aligned). A channel that has fetched its descriptor (the unit's M7 and M8, 2026-12-21) leaves
# DSCPTR_CUR past the words it read, and its fetched CFG is FLOW stop with NDSIZE 0 (the
# descriptor words' masks), so it never reads the pointer again; the channel being started is
# always held to its exact value. The fill and flush ops write and invalidate only those windows.
MDMA_SRC, MDMA_DST, MDMA_DESC = 0x89FE0000, 0x89FE8000, 0x89FF0000
MDMA_WIN = 0x8000                       # each data window, bytes
MDMA_DESC_END = MDMA_DESC + 0x100
MDMA_LIST = ('NXT', 'ADDR', 'CFG', 'XCNT', 'XMOD', 'YCNT', 'YMOD')     # HRM Table 19-15
MDMA_ARRAY = MDMA_LIST[1:]                                              # HRM Table 19-14
MDMA_SETS = (('LSRC', MDMA_DESC, MDMA_LIST), ('LDST', MDMA_DESC + 0x40, MDMA_LIST),
             ('ASRC', MDMA_DESC + 0x80, MDMA_ARRAY), ('ADST', MDMA_DESC + 0xC0, MDMA_ARRAY))
MDMA_NAMES = {'MSRC': MDMA_SRC, 'MDST': MDMA_DST}
for _set, _base, _words in MDMA_SETS:
    for _k, _w in enumerate(_words):
        MDMA_NAMES['%s_%s' % (_set, _w)] = _base + 4 * _k
DMA_REGS = ('DSCPTR_NXT', 'ADDRSTART', 'XCNT', 'XMOD', 'YCNT', 'YMOD', 'DSCPTR_CUR')
_mdma_kinds = {'TIMER0_RUN_CLR': (KIND_ACTION, 0, None),
               'TIMER0_STOP_CFG': (KIND_STATE, 0xFF, 'TIMER0_STOP_CFG'),
               'TIMER0_STOP_CFG_SET': (KIND_ACTION, 0, 'TIMER0_STOP_CFG')}
for _ch in (16, 17):
    for _r in DMA_REGS + ('CFG',):
        _n = 'DMA%d_%s' % (_ch, _r)
        _mdma_kinds[_n] = (KIND_STATE, 0xFFFFFFFF, _n)
    _mdma_kinds['DMA%d_STAT' % _ch] = (KIND_W1C, 0x7, None)      # IRQDONE, IRQERR, PIRQ
for _s in (54, 55):
    _mdma_kinds['SEC0_SCTL%d' % _s] = (KIND_STATE, 0xFFFFFFFF, 'SEC0_SCTL%d' % _s)
    _mdma_kinds['SEC0_SSTAT%d' % _s] = (KIND_W1C, 0x302, None)  # ERR, PND, ACT
for _n in MDMA_NAMES:
    if _n not in ('MSRC', 'MDST'):
        _mdma_kinds[_n] = (KIND_ACTION, 0, None)    # scratch RAM: guarded, not put back
_mdma_guard = {}
for _ch in (16, 17):
    for _r in DMA_REGS:
        _mdma_guard['DMA%d_%s' % (_ch, _r)] = _r in ('XCNT', 'YCNT')
for _n in MDMA_NAMES:
    if _n not in ('MSRC', 'MDST'):
        _mdma_guard[_n] = _n.endswith(('_XCNT', '_YCNT'))
CASE_TIERS['case-mdma0'] = dict(
    CASE_TIERS['case-timer6'], file='cases/mdma0.case',
    reads=[(0x20043000, 0x200431FF, 'TIMER0: the routine\'s pre-checks and its stop'),
           (0x20040000, 0x2004017F, 'PORTA-C: the pin check'),
           (0x20046000, 0x2004600B, 'WDOG0 CTL, CNT, STAT: the clock cross-check'),
           (0x20004010, 0x20004013, 'SEC0_FCTL'),
           (0x200049B0, 0x200049BF, 'SEC0 SCTL and SSTAT 54 and 55: MDMA0\'s two sources'),
           (0x2008C000, 0x2008C04F, 'DMA16 (MDMA0 source)'),
           (0x2008D000, 0x2008D04F, 'DMA17 (MDMA0 destination)'),
           (MDMA_SRC, MDMA_DESC_END - 1, 'the scratch windows and descriptor sets')],
    kinds=_mdma_kinds,
    deny_lifted={0x2008C000: 'DMA16/17: MDMA0, its own rows only',
                 0x20004000: 'SEC0: SCTL and SSTAT of sources 54 and 55 only',
                 0x89F00000: 'the load region: the descriptor words above the results area'},
    # MDMA0 idle and unused, its two SEC sources unused and their statuses clear
    precheck=[(0x2008C008, 0xFFFFFFFF), (0x2008D008, 0xFFFFFFFF), (0x2008C030, 0x707),
              (0x2008D030, 0x707), (0x200049B0, 0xFFFFFFFF), (0x200049B8, 0xFFFFFFFF),
              (0x200049B4, 0x302), (0x200049BC, 0x302)],
    names=MDMA_NAMES, guard=_mdma_guard, guard_on=(0x2008C008, 0x2008D008),
    # {guarded word: (its channel's CFG, keep clear, keep set)}: the bound while that channel is
    # enabled and another register is being started (the comment above)
    guard_running={'DMA16_DSCPTR_CUR': (0x2008C008, 0x7600FF03, 0x89FF0000),
                   'DMA17_DSCPTR_CUR': (0x2008D008, 0x7600FF03, 0x89FF0000)},
    fill=(MDMA_SRC, MDMA_DESC), flush=(MDMA_SRC, MDMA_DESC_END), fill_max=0x2000,
    # DMA_CFG.FLOW values a case may write: stop, descriptor list, descriptor array (Table 19-26)
    flows={'DMA16_CFG': (0, 4, 5), 'DMA17_CFG': (0, 4, 5)},
    op_max=15, ack='mask', r_case='M0')
# SEC0's source 18 (cases/sec.case, README "SEC latching"): TIMER0_TMR7's source (HRM Table
# 8-2), which the test OS never enables, made pending by SEC0_RAISE and by timer 7's data
# request (a level source, HRM Table 21-2). The source is never enabled to the core (IEN), the
# fault interface (FEN) or the error path (ERREN): it can pend and nothing more. The case routine's
# timer is 7, with case-timer2's rows and pin check. writes.tsv denies SEC0 to every pass; this
# tier alone lifts that row for its own rows (SCTL18, SSTAT18, RAISE and END with the value 18).
_sec_kinds = dict(timer_kinds(7))
_sec_kinds.update({'SEC0_SCTL18': (KIND_STATE, 0xFFFFFFFF, 'SEC0_SCTL18'),
                   'SEC0_SSTAT18': (KIND_W1C, 0x302, None),        # ERR, PND, ACT
                   'SEC0_RAISE': (KIND_ACTION, 0, None), 'SEC0_END': (KIND_ACTION, 0, None)})
CASE_TIERS['case-sec'] = dict(
    CASE_TIERS['case-timer2'], file='cases/sec.case', kinds=_sec_kinds,
    reads=CASE_TIERS['case-timer']['reads'][:-2] + [
        (0x20004000, 0x20004037, 'SEC0 global and fault registers'),
        (0x20004400, 0x2000441F, 'SEC0 core interface 0'),
        (0x20004800, 0x20004A7F, 'SEC0 SCTL and SSTAT 0 to 79')],
    deny_lifted={0x20004000: 'SEC0: source 18\'s SCTL and SSTAT, RAISE and END of 18 only'},
    # source 18 disabled with nothing pending or active; the fault interface off
    precheck=[(0x20004890, 0xFFFFFFFF), (0x20004894, 0x302), (0x20004010, 0xFFFFFFFF)],
    # SCI 0's registers (HRM Table A-51), read only
    names={'SEC0_%s0' % r: 0x20004400 + 4 * k for k, r in enumerate(
        ('CCTL', 'CSTAT', 'CPND', 'CACT', 'CPMSK', 'CGMSK', 'CPLVL', 'CSID'))},
    ack='mask', r_case='S0')
CASE_TIER_NAMES = list(CASE_TIERS)
PASSES += [t for t in CASE_TIERS if t not in PASSES]
PASSES.append('mask-bits')                  # the single-bit pass: bits_plan


def case_names(tier):
    """{name: address} the case files may use, beside hex addresses: the HRM's names of the
    tier's device (TIMER0_RUN; RUN for short), TMRn_CFG/CNT/PER/WID/DLY, and the other names
    the reads need (WDOG0_STAT, PORTA_FER, TRU0_GCTL, SEC0_FCTL, SEC0_SCTLn, SEC0_SSTATn)."""
    out = {}
    for a, w, inst, name in registers():
        if '[' not in name and w == 32:
            out.setdefault(name, a)
    for n in range(8):
        for r in ('CFG', 'CNT', 'PER', 'WID', 'DLY'):
            out['TMR%d_%s' % (n, r)] = tmr(n, r)
    for k in list(out):
        if k.startswith('TIMER0_'):
            out[k[len('TIMER0_'):]] = out[k]
    for n in range(0, 100):
        out['SEC0_SCTL%d' % n] = 0x20004800 + 8 * n
        out['SEC0_SSTAT%d' % n] = 0x20004804 + 8 * n
    for k, a in CORE_TIMER.items():
        out.setdefault(k, a)
    out.update(CASE_TIERS.get(tier, {}).get('names', {}))
    return out


def reg_name(addr, _cache={}):
    """A register's name for the listings (the HRM's, TMRn_ for the timers), else its address."""
    if 'r' not in _cache:
        r = {}
        for a, _, _, name in registers():
            if '[' not in name:
                r.setdefault(a, name)
        for n in range(8):
            for x in ('CFG', 'CNT', 'PER', 'WID', 'DLY'):
                r[tmr(n, x)] = 'TMR%d_%s' % (n, x)
        for k, a in CORE_TIMER.items():
            r.setdefault(a, k)
        for k, a in MDMA_NAMES.items():
            r.setdefault(a, k)
        _cache['r'] = r
    return _cache['r'].get(addr, '%08x' % addr)


def case_allow(tier, core='master', writes_path=None, regs=None):
    """The tier's write list from writes.tsv: [(addr, name, keep_clear, keep_set, kind, vmask,
    save_as, reason)]. Only `case` rows of the tier; any deny row touching one refuses the whole
    tier (deny wins); every register on it needs its kind in the tier."""
    t = CASE_TIERS[tier]
    w = ranges(writes_path or os.path.join(HERE, 'writes.tsv'), core)
    out = []
    for s, e, rule, r in w:
        if rule != 'case' or r.get('tier') != tier:
            continue
        for d_s, d_e, d_rule, d_r in w:
            if d_rule == 'deny' and s <= d_e and e >= d_s and d_s not in t.get('deny_lifted', {}):
                sys.exit('writes.tsv: the %s row %08x-%08x touches a deny row (%s): a deny wins'
                         % (tier, s, e, d_r['reason']))
        if e - s != 3 or s % 4:
            sys.exit('writes.tsv: a %s row is one 32-bit register, not %08x-%08x' % (tier, s, e))
        name = reg_name(s)
        if name not in t['kinds']:          # another name of the address (SEC0_SSTATn)
            name = next((n for n, a in sorted(case_names(tier).items()) if a == s and
                         n in t['kinds']), name)
        kind = t['kinds'].get(name)
        if kind is None:
            sys.exit('writes.tsv: %s (%08x) is in %s but the tier says nothing of how it is put '
                     'back (CASE_TIERS kinds)' % (name, s, tier))
        clear = 0 if r.get('clear', '-') in ('-', '', None) else int(r['clear'], 16)
        keep = 0 if r.get('set', '-') in ('-', '', None) else int(r['set'], 16)
        if clear & keep and not clear == keep == 0xFFFFFFFF:      # both all ones: put back only
            sys.exit('writes.tsv: %s keeps bits %08x both clear and set' % (name, clear & keep))
        out.append((s, name, clear, keep, kind[0], kind[1], kind[2], r['reason']))
    return out


class CaseError(Exception):
    """A case file the compiler refuses."""


def case_value(text, timer):
    """A number of a case file: hex, decimal, `TBIT` (the case's timer's bit), `|` between."""
    v = 0
    for part in text.split('|'):
        part = part.strip()
        if part == 'TBIT':
            v |= 1 << timer
        else:
            v |= int(part, 0)
    return v & 0xFFFFFFFF


def parse_rule(text):
    """{kind, args} of a `; rule` comment: exact [V], time from=LABEL sclk=N tol=T, slope
    [per=X] [tol=T], range [min=A] [max=B], order, report."""
    p = text.split()
    if not p:
        return None
    kind, args = p[0], {}
    for x in p[1:]:
        if '=' in x:
            k, _, v = x.partition('=')
            args[k] = v
        else:
            args['value'] = x
    if kind not in ('exact', 'time', 'slope', 'range', 'order', 'report'):
        raise CaseError('unknown compare rule %r' % kind)
    if kind == 'time' and not ('from' in args and 'sclk' in args):
        raise CaseError('a time rule needs from=LABEL and sclk=N')
    return dict(kind=kind, args=args)


def read_cases(path, tier):
    """The cases of a case file: [{name, timer, predict, emu, ops: [{op, args, rule, label,
    line}]}], with `block NAME ... endblock` bodies put in where `include NAME` stands."""
    with open(path) as f:
        lines = f.read().split('\n')
    blocks, cases, cur, blk, timer = {}, [], None, None, None
    for no, raw in enumerate(lines, 1):
        body, _, rule = raw.partition(';')
        rule = rule.split('#', 1)[0]
        p = body.split('#', 1)[0].split()
        if not p:
            continue
        where = '%s:%d' % (os.path.basename(path), no)
        k = p[0]
        try:
            if k == 'tier':
                if p[1] != tier:
                    raise CaseError('the file is for tier %s, not %s' % (p[1], tier))
            elif k == 'timer' and cur is None:
                timer = int(p[1])
            elif k == 'block':
                blk = blocks.setdefault(p[1], [])
            elif k == 'endblock':
                blk = None
            elif k == 'case':
                cur = dict(name=p[1], timer=timer, predict=[], emu=[], ops=[], line=where)
                cases.append(cur)
            elif cur is None and blk is None:
                raise CaseError('%r outside a case' % k)
            elif k in ('predict', 'emu'):
                (cur or {}).setdefault(k, []).append(raw.split(k, 1)[1].strip())
            elif k == 'timer':
                cur['timer'] = int(p[1])
            elif k == 'include':
                if p[1] not in blocks:
                    raise CaseError('no block %s' % p[1])
                (blk if blk is not None else cur['ops']).extend(
                    dict(o, line=where + ' (from %s)' % o['line']) for o in blocks[p[1]])
            elif k == 'end' and blk is None:
                cur['ops'].append(dict(op='end', args=[], rule=None, label=None, line=where))
                cur = None
            else:
                if k not in CASE_OPS:
                    raise CaseError('unknown op %r' % k)
                label = None
                args = []
                for x in p[1:]:
                    if x.startswith('@'):
                        label = x[1:]
                    else:
                        args.append(x)
                op = dict(op=k, args=args, rule=parse_rule(rule) if rule.strip() else None,
                          label=label, line=where)
                (blk if blk is not None else cur['ops']).append(op)
        except (CaseError, ValueError, IndexError) as e:
            raise CaseError('%s: %s' % (where, e))
    if cur is not None:
        raise CaseError('%s: case %s has no end' % (os.path.basename(path), cur['name']))
    return cases


def compile_cases(tier, path=None, allow=None, only=None):
    """The tier's cases compiled: (cases, plan bytes). Each case: {name, timer, writes, ops
    (with step, words, addr), max_records, labels, predict, emu}. Refuses (CaseError) a case
    that writes outside the tier's list or its kept bits, a write with no `save` of its register
    before it (its restore would be missing), a TMODE the tier does not allow, a read outside
    the tier's read ranges, a timer without a pin entry, a CLI window or a case longer than its
    bound, an open CLI or loop at the end, nested CLIs, loops deeper than two."""
    t = CASE_TIERS[tier]
    path = path or os.path.join(HERE, t['file'])
    allow = allow if allow is not None else case_allow(tier)
    by_addr = {a[0]: a for a in allow}
    names = case_names(tier)
    cases = read_cases(path, tier)
    if only is not None:
        cases = [c for c in cases if c['name'] in only]
    seen = set()
    out = []
    words = []
    for c in cases:
        if c['name'] in seen:
            raise CaseError('case %s twice' % c['name'])
        seen.add(c['name'])
        timer = c['timer']
        if timer not in t['timers'] or timer not in t['pins']:
            raise CaseError('%s: timer %s is not one of the tier\'s (%s): no pin entry'
                            % (c['line'], timer, t['timers']))

        def addr_of(x, op):
            k = x.upper()
            if k.startswith('TMR_'):
                k = 'TMR%d_%s' % (timer, k[4:])
            if k in names:
                return names[k]
            try:
                return int(x, 16) if not x.startswith('0x') else int(x, 0)
            except ValueError:
                raise CaseError('%s: no register %s' % (op['line'], x))
        ops, saved, cli, loops, writes, cli_base = [], set(), None, [], False, 1
        mult = [1]                     # loop multipliers, for the bounds and the record count
        cli_cycles, case_cycles, nrec = 0, 0, 1     # the pin record
        labels = {}
        for step, o in enumerate(c['ops'], 1):
            op, a = o['op'], o['args']
            code, n = CASE_OPS[op]
            flags = 0
            if op == 'poll' and len(a) == 5 and a[4] == 'continue':
                flags, a = 1, a[:4]
            if len(a) != n:
                raise CaseError('%s: %s takes %d operands' % (o['line'], op, n))
            ins = [code | flags << 8 | step << 16]
            addr = None
            rec = 0
            cost = 20
            if op in ('fill', 'flush') and op not in t:
                raise CaseError('%s: %s: the tier has no scratch window' % (o['line'], op))
            if op in ('rd', 'wr', 'sample', 'poll', 'check', 'save', 'fill', 'flush'):
                addr = addr_of(a[0], o)
                ins.append(addr)
            if op in ('rd', 'sample', 'poll', 'check', 'save'):
                if not any(s <= addr and addr + 3 <= e for s, e, _ in t['reads']):
                    raise CaseError('%s: %08x is not in the tier\'s read ranges' % (o['line'],
                                                                                   addr))
            if op == 'wr':
                v = case_value(a[1], timer)
                ins.append(v)
                ent = by_addr.get(addr)
                if ent is None:
                    raise CaseError('%s: a write to %s (%08x): not in writes.tsv\'s %s rows '
                                    '(deny by default)' % (o['line'], a[0], addr, tier))
                _, name, kclear, kset, kind, _, save_as, _ = ent
                if v & kclear:
                    raise CaseError('%s: %s <- %08x sets kept-clear bits %08x'
                                    % (o['line'], name, v, v & kclear))
                if v & kset != kset:
                    raise CaseError('%s: %s <- %08x clears kept-set bits %08x%s'
                                    % (o['line'], name, v, kset & ~v,
                                       ' (OUTDIS: the timer\'s output buffer must stay '
                                       'disabled)' if name.endswith('_CFG') else ''))
                if name.endswith('_CFG') and name.startswith('TMR') and v & 0xF not in \
                        t['tmodes']:
                    raise CaseError('%s: %s <- %08x: TMODE %d is not one the tier allows (%s)'
                                    % (o['line'], name, v, v & 0xF, t['tmodes']))
                if v == 0 and t.get('guard', {}).get(name):
                    raise CaseError('%s: %s <- 0: a count of 0 (the routine refuses a start with '
                                    'one)' % (o['line'], name))
                if name in t.get('flows', {}) and ((v >> 12) & 7 not in t['flows'][name] or
                                                   (v >> 16) & 7 == 7):
                    raise CaseError('%s: %s <- %08x: FLOW %d or NDSIZE %d is not one the tier '
                                    'allows (FLOW %s, NDSIZE 0 to 6)'
                                    % (o['line'], name, v, (v >> 12) & 7, (v >> 16) & 7,
                                       t['flows'][name]))
                if save_as and save_as not in saved:
                    raise CaseError('%s: a write to %s with no `save %s` before it: its '
                                    'restore would be missing' % (o['line'], name, save_as))
                writes = True
                rec, cost = 1, 22 + 20
            elif op == 'fill':
                cnt, seed, inc = (case_value(x, timer) for x in a[1:4])
                lo, hi = t['fill']
                if addr % 4 or not lo <= addr or not 0 < cnt <= t['fill_max'] or \
                        addr + 4 * cnt > hi:
                    raise CaseError('%s: fill %08x of %d words: outside the scratch windows '
                                    '%08x to %08x (at most %d words)'
                                    % (o['line'], addr, cnt, lo, hi, t['fill_max']))
                ins += [cnt, seed, inc]
                writes = True
                rec, cost = 1, 4 * cnt + 60
            elif op == 'flush':
                cnt = case_value(a[1], timer)
                lo, hi = t['flush']
                if not lo <= addr or not 0 < cnt <= hi - lo or addr + cnt > hi:
                    raise CaseError('%s: flush %08x of %d bytes: outside %08x to %08x'
                                    % (o['line'], addr, cnt, lo, hi))
                ins.append(cnt)
                rec, cost = 1, 12 * (cnt // 32 + 2) + 60
            elif op == 'save':
                ent = by_addr.get(addr)
                if ent is None or ent[4] == KIND_ACTION:
                    raise CaseError('%s: save %s: not a register the tier keeps'
                                    % (o['line'], a[0]))
                saved.add(ent[1])
                rec, cost = 1, CASE_READ_COST + 20
            elif op in ('rd', 'check'):
                if op == 'check':
                    ins += [case_value(a[1], timer), case_value(a[2], timer)]
                rec, cost = 1, CASE_READ_COST + 20
            elif op == 'sample':
                cnt, gap = case_value(a[1], timer), case_value(a[2], timer)
                if cnt == 0:
                    raise CaseError('%s: sample of 0 reads' % o['line'])
                ins += [cnt, gap]
                rec, cost = cnt, cnt * (CASE_READ_COST + 60) + (cnt - 1) * gap
            elif op == 'poll':
                mask, val, most = (case_value(x, timer) for x in a[1:4])
                if most == 0:
                    raise CaseError('%s: a poll needs a bound' % o['line'])
                ins += [mask, val, most]
                rec, cost = 1, most + CASE_READ_COST + 40
            elif op == 'wait':
                ins.append(case_value(a[0], timer))
                cost = ins[-1] + 40
            elif op in ('stamp', 'sti'):
                rec = 1
                if op == 'sti':
                    if cli is None:
                        raise CaseError('%s: sti without cli' % o['line'])
                    if cli_cycles > cli:
                        raise CaseError('%s: the interrupts-off window can take %d cycles, '
                                        'more than its %d' % (o['line'], cli_cycles, cli))
                    cli = None
            elif op == 'cli':
                most = case_value(a[0], timer)
                if cli is not None:
                    raise CaseError('%s: cli inside a cli window' % o['line'])
                if not 0 < most <= t['cli_cap']:
                    raise CaseError('%s: cli %d: the bound is 1 to %d cycles'
                                    % (o['line'], most, t['cli_cap']))
                ins.append(most)
                cli, cli_cycles, cli_base = most, 0, mult[-1]
            elif op == 'loop':
                cnt = case_value(a[0], timer)
                if not 0 < cnt <= 1000 or len(loops) == 2:
                    raise CaseError('%s: loop of %d, or deeper than two' % (o['line'], cnt))
                ins.append(cnt)
                loops.append((cnt, cli))
                mult.append(mult[-1] * cnt)
            elif op == 'next':
                if not loops:
                    raise CaseError('%s: next without loop' % o['line'])
                cnt, at = loops.pop()
                mult.pop()
                if at != cli:
                    raise CaseError('%s: a loop must open and close inside the same cli window'
                                    % o['line'])
            elif op == 'end':
                if cli is not None or loops:
                    raise CaseError('%s: case %s ends with a cli window or a loop open'
                                    % (o['line'], c['name']))
            nrec += rec * mult[-1]
            case_cycles += cost * mult[-1]
            if cli is not None and op != 'cli':
                cli_cycles += cost * (mult[-1] // cli_base)
            if o['label']:
                labels[o['label']] = step       # a label again: `time` takes the latest
            ops.append(dict(o, step=step, code=code, words=ins, addr=addr))
        if case_cycles > t['case_cap']:
            raise CaseError('%s: case %s can take %d cycles, more than its %d'
                            % (c['line'], c['name'], case_cycles, t['case_cap']))
        seen_labels = set()
        for o in ops:
            r = o['rule']
            if r and r['kind'] == 'time' and r['args']['from'] not in seen_labels:
                raise CaseError('%s: time from=%s: no label of that name before it'
                                % (o['line'], r['args']['from']))
            if o['label']:
                seen_labels.add(o['label'])
        fc = t.get('first_check')
        if fc and writes:
            first = next(k for k, o in enumerate(ops) if o['op'] == 'wr')
            if not any(o['op'] == 'check' and o['addr'] == fc[0] and o['words'][-2:] == [
                    fc[1], fc[2]] for o in ops[:first]):
                raise CaseError('%s: case %s writes before `check %08x %#x %#x` (the tier needs '
                                'it first)' % (c['line'], c['name'], fc[0], fc[1], fc[2]))
        kept = sum(1 for a in allow if a[4] != KIND_ACTION)
        nrec += 1 + 1 + (kept if writes else 0)     # abort, stop, restores
        out.append(dict(name=c['name'], timer=timer, writes=writes, ops=ops, labels=labels,
                        first=len(words), max_records=nrec, predict=c['predict'], emu=c['emu'],
                        cycles=case_cycles))
        for o in ops:
            words += o['words']
    data = struct.pack('<5I', CASE_MAGIC, VERSION, CASE_MODE, len(out), len(words))
    data += b''.join(struct.pack('<3I', c['first'], c['timer'], 1 if c['writes'] else 0)
                     for c in out)
    data += b''.join(struct.pack('<I', w) for w in words)
    if len(data) > PLAN_MAX:
        raise CaseError('the plan is %d bytes, over its %d' % (len(data), PLAN_MAX))
    return out, data


def case_blocks(cases):
    """The session's blocks: one a case, its entries the records it can write at most (the
    addresses its ops name, for the hang message)."""
    out = []
    for c in cases:
        addrs = [o['addr'] for o in c['ops'] if o['addr'] is not None] or [TIMER0]
        lst = [(addrs[k % len(addrs)], 4, None, {'case': c['name']})
               for k in range(c['max_records'])]
        out.append(('case %s' % c['name'], lst))
    return out


V3_FIELDS = ['ADDED', 'EVT3', 'EXC', 'CAUSE', 'L0CNT', 'L0PC', 'L1CNT', 'L1PC', 'HSEQ', 'ARMED',
             'TIMER', 'TBIT', 'PC', 'STEP', 'FLAGS', 'T0', 'CLION', 'CLIT0', 'CLIMAX', 'IMASK',
             'ABORT', 'ABORTV', 'ABORTA', 'RESULT', 'RFAIL', 'LDEPTH', 'DONE', 'OPA', 'OPB',
             'OPC', 'OPD']


def constants3(tier):
    t = CASE_TIERS[tier]
    c = {k: v for k, v in constants().items() if not k.startswith('V_')}
    c.update(('V_%s' % k, 4 * i) for i, k in enumerate(V3_FIELDS))
    c.update(('Q_%s' % k, 4 * i) for i, k in enumerate(Q_FIELDS))
    assert c['V_L1PC'] + 4 <= 60      # `P1 += V_L0CNT` is a 7-bit immediate
    c.update(VAR3_BYTES=4 * len(V3_FIELDS), Q_TABLE=4 * len(Q_FIELDS), MODE=CASE_MODE,
             CASE_MAGIC=CASE_MAGIC, ST_TIMEOUT=ST_TIMEOUT, ST_CHECK=ST_CHECK,
             ST_ABORT=ST_ABORT, ST_STOP=ST_STOP, ST_RESTORE=ST_RESTORE, ST_SAVED=ST_SAVED,
             ST_WROTE=ST_WROTE, ST_RFAIL=ST_RFAIL, A_EXC=A_EXC, A_REFUSED=A_REFUSED,
             A_READ=A_READ, A_TIMEOUT=A_TIMEOUT, A_CHECK=A_CHECK, A_CLI=A_CLI, A_CASE=A_CASE,
             A_BADOP=A_BADOP, A_FULL=A_FULL, RF_ARMED=RF_ARMED, RF_LIST=RF_LIST,
             RF_CLEAR=RF_CLEAR, RF_SET=RF_SET, RF_DENY=RF_DENY, RF_SAVE=RF_SAVE,
             RS_VALUE=RS_VALUE, KIND_W1C=KIND_W1C, OP_MAX=t.get('op_max', OP_MAX_BASE),
             ENTRY_BYTES=20,
             PIN_BYTES=20, PIN_INFO=PIN_STEP << 16 | ST_PIN, STOP_INFO=STOP_STEP << 16,
             RESTORE_INFO=RESTORE_STEP << 16, CLI_CAP=t['cli_cap'], CASE_CAP=t['case_cap'],
             STOP_READS=t['stop_reads'], TIMER_RUN=TIMER0 + 4, TIMER_RUN_CLR=TIMER0 + 0xC,
             TIMER_STOP_CFG_SET=TIMER0 + 0x14, TMR0_CFG=TIMER0 + 0x60)
    return c


def case_tables(tier, allow, pins=None, reads=None):
    """The tables compiled into the case routine: the allow list {addr, keep clear, keep set,
    kind, verify mask}, the keep area, the pin table {timer, FER, bit, MUX, field} and the read
    ranges."""
    t = CASE_TIERS[tier]
    pins = pins if pins is not None else t['pins']
    reads = reads if reads is not None else [(s, e) for s, e, _ in t['reads']]
    return {'ALLOW': ['\t.long %d' % len(allow)] + ['\t.long %#x, %#x, %#x, %d, %#x' % (
                a, clear, keep, kind, vmask) for a, _, clear, keep, kind, vmask, _, _ in allow],
            'GSAVE': ['\t.space %d' % (4 * max(1, len(allow)))],
            'PINS': ['\t.long %d' % len(pins)] + ['\t.long %d, %#x, %#x, %#x, %#x' % (
                n, fer, bit, mux, field) for n, (_, fer, bit, mux, field) in sorted(pins.items())],
            'RALLOW': ['\t.long %d' % len(reads)] + ['\t.long %#x, %#x' % r for r in reads],
            'PRECHECK': precheck_lines(t.get('precheck', ())),
            # write-1-to-clear acknowledge: the timer's bit (the tiers before case-mdma0, whose
            # builds stay as they were), or the latch's bits that read set under its mask
            'ACKVAL': ['\tR1 = [P5 + V_TBIT];'] if t.get('ack') != 'mask' else ['\tR1 = R0;'],
            'GUARD': guard_lines(t),
            'EXTRAOPS': extra_ops(t),
            'EXTRATAB': ['\t.long _op_fill, _op_flush'] if 'fill' in t else [],
            'GTAB': guard_table(t, allow)}


def guard_bounds(t, name, clear, keep, start, enabled):
    """The masks guarded word `name` (writes.tsv's `clear`, `keep`) is held to when the
    register `start` is being written with EN: its `guard_running` bound when its channel's CFG
    is another register and `enabled` (a callable reading that CFG) has EN set, else its own."""
    r = t.get('guard_running', {}).get(name)
    if r and r[0] != start and enabled(r[0]) & 1:
        return r[1], r[2]
    return clear, keep


def guard_table(t, allow):
    """The guarded words, {address, keep clear, keep set, nonzero, owner CFG, running keep
    clear, running keep set}: each must hold a value of its writes.tsv masks (and not 0 when
    marked) for the routine to let a start through, or of its running masks while its owner
    CFG, another register than the one being started, has EN set (`guard_running`; owner 0 for
    the rest). The allow list's own masks, so the table and the write checks cannot
    disagree."""
    g = t.get('guard')
    if not g:
        return []
    run = t.get('guard_running', {})
    rows = [(a, clear, keep, 1 if g[name] else 0) + (run[name] if name in run else
                                                     (0, clear, keep))
            for a, name, clear, keep, *_ in allow if name in g]
    if len(rows) != len(g):
        sys.exit('writes.tsv: the guarded words %s have no row of the tier'
                 % ', '.join(sorted(set(g) - {n for _, n, *_ in allow})))
    return ['\t.global _gtab', '_gtab:', '\t.long %d' % len(rows)] + [
        '\t.long %#x, %#x, %#x, %d, %#x, %#x, %#x' % r for r in rows]


def guard_lines(t):
    """cases.S's _wr, a case's write (not a restore) after its mask checks: a write with EN
    (bit 0) set to one of the tier's `guard_on` registers calls _guard first; refused
    (RF_GUARD) unless every guarded word holds a value of its masks."""
    if not t.get('guard_on'):
        return []
    out = ['\tCC = BITTST(R5, 0);', '\tIF !CC JUMP 9f;']
    for a in t['guard_on']:
        out += ['\tLDI R0, %#x' % a, '\tCC = R4 == R0;', '\tIF CC JUMP 8f;']
    out += ['\tJUMP 9f;', '8:\tCALL _guard;', '\tR7 = %d;' % RF_GUARD, '\tIF !CC JUMP 4f;', '9:']
    return out


def extra_ops(t):
    """The fill and flush ops and _guard, for a tier with a scratch window. FILL addr n seed
    step: n words seed, seed + step, ... from addr, armed only, inside the fill window; FLUSH
    addr bytes: FLUSHINV of each 32-byte line from addr, inside the flush window (a dirty line
    is written back, every line dropped, so the core's next read sees memory)."""
    if 'fill' not in t:
        return []
    (flo, fhi), (xlo, xhi), most = t['fill'], t['flush'], t['fill_max']
    ops = ['_op_fill:', '\t[--SP] = RETS;', '\t[--SP] = (R7:4, P5:3);', '\tLDA P5, _var',
           '\tP3 = [P5 + V_PC];', '\tR4 = [P3++];', '\tR5 = [P3++];', '\tR6 = [P3++];',
           '\tR3 = [P3++];', '\t[P5 + V_PC] = P3;', '\tR7 = RF_ARMED;',
           '\tR0 = [P5 + V_ARMED];', '\tCC = R0 == 0;', '\tIF CC JUMP 8f;', '\tR7 = RF_LIST;',
           '\tLDI R0, %#x' % flo, '\tCC = R4 < R0 (IU);', '\tIF CC JUMP 8f;', '\tR0 = 3;',
           '\tR0 = R0 & R4;', '\tCC = R0 == 0;', '\tIF !CC JUMP 8f;', '\tCC = R5 == 0;',
           '\tIF CC JUMP 8f;', '\tLDI R0, %#x' % most, '\tCC = R0 < R5 (IU);',
           '\tIF CC JUMP 8f;', '\tR0 = R5 << 2;', '\tR0 = R0 + R4;', '\tLDI R1, %#x' % fhi,
           '\tCC = R1 < R0 (IU);', '\tIF CC JUMP 8f;', '\tP0 = R4;', '\tP1 = R5;',
           '1:\t[P0++] = R6;', '\tR6 = R6 + R3;', '\tP1 += -1;', '\tCC = P1 == 0;',
           '\tIF !CC JUMP 1b;', '\tSSYNC;', '\tR0 = R4;', '\tR1 = ST_WROTE;', '\tR2 = R5;',
           '\tCALL _rec;', '\tIF !CC JUMP _ret_full;', '\tJUMP _ret_ok;',
           '8:\tLDA P5, _var', '\tR0 = A_REFUSED;', '\t[P5 + V_ABORT] = R0;',
           '\t[P5 + V_ABORTA] = R4;', '\t[P5 + V_ABORTV] = R7;', '\tJUMP _ret_fail;', '',
           '_op_flush:', '\t[--SP] = RETS;', '\t[--SP] = (R7:4, P5:3);', '\tLDA P5, _var',
           '\tP3 = [P5 + V_PC];', '\tR4 = [P3++];', '\tR5 = [P3++];', '\t[P5 + V_PC] = P3;',
           '\tR7 = RF_LIST;', '\tLDI R0, %#x' % xlo, '\tCC = R4 < R0 (IU);', '\tIF CC JUMP 8f;',
           '\tCC = R5 == 0;', '\tIF CC JUMP 8f;', '\tLDI R0, %#x' % (xhi - xlo),
           '\tCC = R0 < R5 (IU);', '\tIF CC JUMP 8f;', '\tR6 = R4 + R5;', '\tLDI R1, %#x' % xhi,
           '\tCC = R1 < R6 (IU);', '\tIF CC JUMP 8f;', '\tR0 = -32 (X);', '\tR0 = R0 & R4;',
           '\tP0 = R0;', '1:\tFLUSHINV [P0++];', '\tR0 = P0;', '\tCC = R0 < R6 (IU);',
           '\tIF CC JUMP 1b;', '\tSSYNC;', '\tR0 = R4;', '\tR1 = ST_OK;', '\tR2 = R5;',
           '\tCALL _rec;', '\tIF !CC JUMP _ret_full;', '\tJUMP _ret_ok;',
           '8:\tLDA P5, _var', '\tR0 = A_REFUSED;', '\t[P5 + V_ABORT] = R0;',
           '\t[P5 + V_ABORTA] = R4;', '\t[P5 + V_ABORTV] = R7;', '\tJUMP _ret_fail;', '']
    if t.get('guard'):
        ops += ['/* _guard: CC set when every word of _gtab holds a value of its masks (and not',
                ' * 0 when marked): its running masks when its owner CFG is not R4 (the register',
                ' * being started) and reads EN set. Uses R0-R3, P0-P2 (through _rd), R5, R6. */',
                '_guard:', '\t[--SP] = RETS;', '\t[--SP] = (R7:4, P5:3);', '\tLDA P3, _gtab',
                '\tR7 = [P3++];', '1:\tCC = R7 == 0;', '\tIF CC JUMP 3f;', '\tR7 += -1;',
                '\tR0 = [P3];', '\tCALL _rd;', '\tIF !CC JUMP 4f;', '\tR5 = R0;',
                '\tR6 = 0;', '\tR0 = [P3 + 16];', '\tCC = R0 == 0;', '\tIF CC JUMP 6f;',
                '\tCC = R0 == R4;', '\tIF CC JUMP 6f;', '\tCALL _rd;', '\tIF !CC JUMP 4f;',
                '\tCC = BITTST(R0, 0);', '\tIF !CC JUMP 6f;', '\tR6 = 16;',
                '6:\tP0 = R6;', '\tP0 = P3 + P0;', '\tR0 = R5;', '\tR1 = [P0 + 4];',
                '\tR1 = R1 & R0;', '\tCC = R1 == 0;', '\tIF !CC JUMP 4f;', '\tR1 = [P0 + 8];',
                '\tR2 = R1 & R0;', '\tCC = R2 == R1;', '\tIF !CC JUMP 4f;', '\tR1 = [P3 + 12];',
                '\tCC = R1 == 0;', '\tIF CC JUMP 2f;', '\tCC = R0 == 0;', '\tIF CC JUMP 4f;',
                '2:\tP3 += 28;', '\tJUMP 1b;', '3:\tCC = R0 == R0;', '\tJUMP 5f;',
                '4:\tCC = R0 < R0;', '5:\t(R7:4, P5:3) = [SP++];', '\tRETS = [SP++];', '\tRTS;',
                '']
    return ops


def precheck_lines(checks):
    """cases.S's armed pre-flight beyond its own: each (address, mask) read, error 11 unless
    the masked bits read 0. Empty for the tiers without one (their builds are as before)."""
    out = []
    for a, m in checks:
        out += ['\tLDI R0, %#x' % a, '\tCALL _rd;', '\tIF !CC JUMP .Lerr12;',
                '\tLDI R1, %#x' % m, '\tR0 = R0 & R1;', '\tCC = R0 == 0;',
                '\tIF !CC JUMP .Lerr11;']
    return out


def build_cases(tier, core='master', allow=None, pins=None, reads=None, stem=None):
    """The case routine for `tier`, build/cases-<tier>.bin, with the tier's write list (or
    `allow`), pin table and read ranges compiled in. `stem` names a test build."""
    allow = allow if allow is not None else case_allow(tier, core)
    with open(os.path.join(HERE, 'cases.S')) as f:
        src = preprocess(f.read(), core, constants3(tier), case_tables(tier, allow, pins, reads))
    return assemble(src, stem or 'cases-' + tier, '_case_entry', core)


def case_rule_text(r):
    if not r:
        return None
    return ':'.join([r['kind']] + ['%s=%s' % kv for kv in sorted(r['args'].items())])


def default_rule(op):
    return {'rd': 'exact', 'wr': 'exact', 'check': 'exact', 'save': 'exact', 'poll': 'exact',
            'sample': 'report', 'stamp': 'report', 'sti': 'report'}.get(op)


def case_rows_of(cases, recs_by_case):
    """The record file's rows of a case pass: per case, in order, the pin record (step
    `CASE.pin`), each op's records (`CASE.STEP.K`, K counting that step's records: loops and
    samples), an abort (`CASE.abort`), the stop (`CASE.stop`), each register put back
    (`CASE.restore`) and the end (`CASE.end`: done, aborted, hang or skipped). Classes: `op=`,
    `cyc=` (core cycles since the case started), `reads=` (a poll), `rule=` (how compare treats
    it), `reason=`."""
    rows = []
    for ci, c in enumerate(cases):
        name = c['name']
        recs = recs_by_case.get(ci)
        if recs is None or recs == 'skipped':
            rows.append((0, 4, '%s.end' % name, 'skipped' if recs == 'skipped' else 'hang', '-',
                         []))
            continue
        by_step = {o['step']: o for o in c['ops']}
        count = {}
        for a, step, aux, st, v1, v2 in recs:
            if st == ST_BLOCK:
                cls = ['cyc=%d' % v2] + (['reason=%s' % ABORTS.get(v1, v1)] if v1 else [])
                rows.append((0, 4, '%s.end' % name, 'aborted' if v1 else 'done', '%08x' % v1,
                             cls))
                continue
            if step == PIN_STEP and st == ST_PIN:
                rows.append((a, 4, '%s.pin' % name, 'ok', '%08x' % v1, ['mux=%08x' % v2]))
                continue
            if step == STOP_STEP:
                rows.append((a, 4, '%s.stop' % name, 'stopped' if st == ST_STOP else
                             'STOP-FAILED', '%08x' % v2, [] if st == ST_STOP else [
                                 'what=%s' % ('still-running' if aux == RS_VALUE else
                                              ABORTS.get(aux, aux))]))
                continue
            if step == RESTORE_STEP:
                rows.append((a, 4, '%s.restore' % name, 'held' if st == ST_RESTORE else
                             'RESTORE-FAILED', '%08x' % v2, ['saved=%08x' % v1] + (
                                 [] if st == ST_RESTORE else ['what=%s' % (
                                     'read-back-differs' if aux == RS_VALUE else
                                     ABORTS.get(aux, aux))])))
                continue
            o = by_step.get(step, {'op': '?', 'rule': None})
            if st == ST_ABORT:
                cls = ['reason=%s' % ABORTS.get(aux, aux), 'step=%d' % step, 'op=%s' % o['op']]
                if aux == A_REFUSED:
                    cls.append('refusal=%s' % REFUSALS.get(v1, v1).replace(' ', '-'))
                elif aux == A_EXC:
                    cls.append('cause=%02x' % v1)
                rows.append((a, 4, '%s.abort' % name, 'abort', '%08x' % v1, cls))
                continue
            k = count.get(step, 0)
            count[step] = k + 1
            res = CASE_RESULTS.get(st, 'st%02x' % st)
            cls = ['op=%s' % o['op'], 'cyc=%d' % v2]
            if o['op'] == 'poll':
                cls.append('reads=%d' % aux)
            rt = case_rule_text(o['rule']) or default_rule(o['op'])
            if rt:
                cls.append('rule=%s' % rt)
            if o.get('label'):
                cls.append('label=%s' % o['label'])
            rows.append((a, 4, '%s.%d.%d' % (name, step, k), res, '%08x' % v1, cls))
    return rows


def case_spec_rows(cases):
    """A rows function for Session and decode: the blocks are the cases, in order."""
    def rows(blocks, recs):
        per = {}
        cur = []
        for r in recs:
            if r[3] == ST_BLOCK:
                cur.append(r)
                per[r[0]] = cur
                cur = []
            else:
                cur.append(r)
        return case_rows_of(cases, per)
    return rows


# --- Comparing case records --------------------------------------------------------------

def file_header(path):
    """{key: value} of a record file's `# key value` lines."""
    hdr = {}
    with open(path) as f:
        for line in f:
            if not line.startswith('#'):
                break
            k, _, v = line[2:].rstrip('\n').partition(' ')
            hdr[k] = v
    return hdr


def case_file_rows(path):
    """(header, [(case, step, k or None, addr, result, value, {class: value})]) of a case pass's
    record file, in file order."""
    hdr, out = {}, []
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
            case, _, rest = p[2].partition('.')
            step, _, k = rest.partition('.')
            cls = {}
            for x in ([] if p[5] == '-' else p[5].split(',')):
                kk, _, vv = x.partition('=')
                cls[kk] = vv
            out.append((case, step, int(k) if k else None, int(p[0], 16), p[3], p[4], cls))
    return hdr, out


def case_r(rows, first='T0'):
    """CCLK/SCLK0 from a file's own read-only first case (`first`: T0, or the tier's `r_case`;
    the slope of WDOG0_STAT, which counts down at SCLK0), or 4 (the CGU decode) when it has
    none: (r, where from)."""
    pts = [(int(c['cyc']), int(v, 16)) for case, _, _, a, res, v, c in rows
           if a == 0x20046008 and res == 'ok' and case == first and 'cyc' in c]
    s = fit_slope(pts)
    if s is not None and s < 0:
        return -1 / s, '%s slope' % first
    return 4.0, 'assumed'


def fit_slope(pts):
    """The least-squares slope of [(x, y)] over runs where x increases (a series split by
    another window starts again); None for fewer than two points."""
    if len(pts) < 2:
        return None
    n = len(pts)
    mx = sum(x for x, _ in pts) / n
    my = sum(y for _, y in pts) / n
    sxx = sum((x - mx) ** 2 for x, _ in pts)
    if sxx == 0:
        return None
    return sum((x - mx) * (y - my) for x, y in pts) / sxx


ABORT_KEY, FAIL_KEY = 1_000_000, 1_000_001


def rule_args(rule):
    kind, _, args = (rule or '').partition(':')
    return kind, dict(x.split('=', 1) for x in args.split(':') if '=' in x)


def case_derive(rows, r):
    """Per case: {case: {'status': text, 'items': {(step, k): (text, number, result)}, 'rules':
    {(step, k): (rule, op, addr)}}}: each ruled record's derived quantity. `time`: the SCLK0
    counts from the latest record before it with its `from` label; `slope`: a sample's counts per
    core cycle (k -1); `range`: its lowest and highest value (k -1); `exact`, `report`, `order`:
    the result and value. An abort, and a stop or restore that failed, are items too."""
    out, last, series = {}, {}, {}
    for case, step, k, a, res, v, c in rows:
        d = out.setdefault(case, {'status': None, 'items': {}, 'rules': {}})
        if step == 'end':
            d['status'] = res + (' (%s)' % c.get('reason', '?') if res == 'aborted' else '')
            continue
        if step == 'abort':
            d['items'][(ABORT_KEY, 0)] = ('abort: %s at step %s' % (c.get('reason'),
                                                                   c.get('step')), None, res)
            d['rules'][(ABORT_KEY, 0)] = ('exact', c.get('op', '?'), a)
            continue
        if step in ('pin', 'stop', 'restore'):
            if res not in ('ok', 'held', 'stopped'):
                d['items'][(FAIL_KEY, a)] = ('%s %s' % (step, res), None, res)
                d['rules'][(FAIL_KEY, a)] = ('exact', step, a)
            continue
        cyc = int(c['cyc']) if 'cyc' in c else None
        if 'label' in c and cyc is not None:
            last[(case, c['label'])] = cyc
        kind, args = rule_args(c.get('rule'))
        key = (int(step), k)
        if kind in ('slope', 'range'):
            key = (int(step), -1)
            series.setdefault((case, key), []).append((cyc, int(v, 16) if res == 'ok' else None))
            d['rules'][key] = (c['rule'], c.get('op', '?'), a)
            continue
        d['rules'][key] = (c.get('rule', 'report'), c.get('op', '?'), a)
        if kind == 'time':
            t0 = last.get((case, args.get('from')))
            if t0 is None or cyc is None or res != 'ok':
                d['items'][key] = (res, None, res)
            else:
                n = (cyc - t0) / r
                d['items'][key] = ('%.0f sclk' % n, n, res)
        else:
            d['items'][key] = ('%s %s' % (res, v) if res != 'ok' else v, None, res)
    for (case, key), pts in series.items():
        good = [(x, y) for x, y in pts if y is not None and x is not None]
        d = out[case]
        if rule_args(d['rules'][key][0])[0] == 'slope':
            s = fit_slope(good)
            d['items'][key] = ('%.4f/cycle' % s if s is not None else 'no fit', s, 'ok')
        else:
            ys = [y for _, y in good]
            d['items'][key] = ('%d..%d' % (min(ys), max(ys)) if ys else 'none',
                               None, 'ok')
    return out


def case_verdict(rule, u, e):
    """'agree', 'DIFFER' or 'report' for one ruled item of the two sides."""
    kind, args = rule_args(rule)
    if kind in ('report', 'order'):
        return 'report'
    if u is None or e is None:
        return 'DIFFER'
    ut, un, ur = u
    et, en, er = e
    if ur != er:
        return 'DIFFER'
    if kind in ('time', 'slope'):
        if un is None and en is None:
            return 'agree'              # the same result with no time on either side
        tol = float(args.get('tol', 25 if kind == 'time' else 1e-3))
        return 'agree' if un is not None and en is not None and abs(un - en) <= tol else 'DIFFER'
    return 'agree' if ut == et else 'DIFFER'


def case_predicted(rule):
    """What a rule says the manual predicts, in words."""
    kind, args = rule_args(rule)
    if kind == 'time':
        return '%s sclk from @%s (tol %s)' % (args['sclk'], args['from'], args.get('tol', 25))
    if kind == 'slope' and 'per' in args:
        return '%s/cycle' % args['per']
    if kind == 'range':
        return '%s..%s' % (args.get('min', '?'), args.get('max', '?'))
    if kind == 'exact' and 'value' in args:
        return args['value']
    return '-'


def case_manual(rule, item):
    """Whether one side's item is what the manual predicts: 'yes', 'NO' or '-' (no
    prediction in the rule)."""
    kind, args = rule_args(rule)
    if item is None:
        return '-'
    text, num, res = item
    try:
        if kind == 'time':
            return 'yes' if num is not None and abs(num - float(args['sclk'])) <= float(
                args.get('tol', 25)) else 'NO'
        if kind == 'slope' and 'per' in args:
            return 'yes' if num is not None and abs(num - float(args['per'])) <= float(
                args.get('tol', 1e-3)) else 'NO'
        if kind == 'range' and ('min' in args or 'max' in args):
            lo, _, hi = text.partition('..')
            return 'yes' if int(lo) >= int(args.get('min', lo)) and int(hi) <= int(
                args.get('max', hi)) else 'NO'
        if kind == 'exact' and 'value' in args:
            return 'yes' if text == args['value'] else 'NO'
    except ValueError:
        return 'NO'
    return '-'


def case_texts(tier):
    """{case: (predict lines, emu lines)} of the tier's case file, for the report."""
    try:
        return {c['name']: (c['predict'], c['emu'])
                for c in read_cases(os.path.join(HERE, CASE_TIERS[tier]['file']), tier)}
    except (OSError, CaseError):
        return {}


def case_report(unit_path, emu_path, known_path=None):
    """The case pass's comparison in Markdown: per case its status on each side and, per ruled
    record, what the manual predicts (the rule in the case file), the unit's result and
    emu-xy's. The check fails on a difference no row of the known list (`case step reason
    removes`; step `*` for the whole case) covers, or on a row that covers none."""
    uh, ur = case_file_rows(unit_path)
    eh, er = case_file_rows(emu_path)
    if uh.get('pass') != eh.get('pass'):
        sys.exit('compare: %s is a %s pass, %s a %s pass' % (unit_path, uh.get('pass'), emu_path,
                                                            eh.get('pass')))
    first = CASE_TIERS.get(uh.get('pass'), {}).get('r_case', 'T0')
    ru, ufrom = case_r(ur, first)
    re_, efrom = case_r(er, first)
    ud, ed = case_derive(ur, ru), case_derive(er, re_)
    known = [(k['case'], k['step'], k['reason'])
             for k in known_rows(known_path, known_setting(eh))]
    used, unlisted = set(), 0
    untimed = eh.get('cpu') != 'timed'
    texts = case_texts(uh.get('pass'))
    lines = ['# hw-sweep case comparison', '',
             '- unit: %s (%s side, r = CCLK/SCLK0 %.3f, %s)' % (
                 os.path.basename(unit_path), uh.get('side'), ru, ufrom),
             '- emu: %s (%s side, cpu tier %s, %s, %s, r %.3f, %s)' % (
                 os.path.basename(emu_path), eh.get('side'), eh.get('cpu', '?'),
                 eh.get('run', 'default run settings'),
                 'strict %s' % eh['strict'] if eh.get('strict') else 'no strict keys', re_,
                 efrom)]
    if uh.get('plan') != eh.get('plan'):
        lines.append('- the plans differ: unit %s, emu %s' % (uh.get('plan'), eh.get('plan')))
    if untimed:
        lines.append('- the emulator side ran untimed: its `time` rules are reported, not '
                     'compared (an MMR read costs one cycle there, about 47 on the unit)')
    cases = []
    for case, *_ in ur + er:
        if case not in cases:
            cases.append(case)
    body = ['', '| Case | Unit | emu-xy |', '|---|---|---|']
    for case in cases:
        body.append('| %s | %s | %s |' % (case, (ud.get(case) or {}).get('status') or '(none)',
                                         (ed.get(case) or {}).get('status') or '(none)'))
    body.append('')
    for case in cases:
        u = ud.get(case, {'items': {}, 'rules': {}})
        e = ed.get(case, {'items': {}, 'rules': {}})
        body += ['## %s' % case, '']
        pr, em = texts.get(case, ([], []))
        body += ['- manual: %s' % ' '.join(pr)] if pr else []
        body += ['- emu-xy today: %s' % ' '.join(em)] if em else []
        body += ['', '| Step | Op | Register | Manual predicts | Unit | as manual | emu-xy | '
                 'as manual | Unit vs emu-xy |', '|---|---|---|---|---|---|---|---|---|']
        for key in sorted(set(u['items']) | set(e['items'])):
            rule, op, a = u['rules'].get(key) or e['rules'].get(key)
            ui, ei = u['items'].get(key), e['items'].get(key)
            verdict = case_verdict(rule, ui, ei)
            if verdict == 'DIFFER' and untimed and rule.startswith('time'):
                verdict = 'report (untimed)'
            if verdict == 'DIFFER':
                hit = next((i for i, (kc, ks, _) in enumerate(known)
                            if kc == case and ks in ('*', str(key[0]))), None)
                if hit is None:
                    unlisted += 1
                else:
                    used.add(hit)
                    verdict = 'differs (known)'
            if key[0] == ABORT_KEY:
                step = 'abort'
            elif key[0] == FAIL_KEY:
                step = 'end'
            else:
                step = '%d' % key[0] if key[1] < 0 else '%d.%d' % key
            body.append('| %s | %s | %s | %s | %s | %s | %s | %s | %s |' % (
                step, op, reg_name(a) if a else '-', case_predicted(rule),
                ui[0] if ui else '(none)', case_manual(rule, ui), ei[0] if ei else '(none)',
                case_manual(rule, ei), verdict))
        body.append('')
    stale = [k for i, k in enumerate(known) if i not in used]
    if stale:
        body += ['## Known entries that no longer differ', ''] + [
            '- %s %s: %s' % k for k in stale] + ['']
    lines.append('- %d differences not on the known list, %d known entries no longer differ'
                 % (unlisted, len(stale)))
    return '\n'.join(lines + body) + '\n', not unlisted and not stale


def case_lines(spec):
    """What a case pass will do, printed before a session opens anything: each register it may
    write with the kept bits, the pin check, the bounds, and the cases."""
    t = CASE_TIERS[spec['tier']]
    out = ['the case routine WRITES only these %d registers, each value checked by the routine '
           'itself (kept-clear bits clear, kept-set bits set), and refuses any other address; '
           'every register marked kept is read before the case and written back and read back '
           'after it, on every path:' % len(spec['allow'])]
    kinds = {KIND_ACTION: 'action', KIND_STATE: 'kept', KIND_W1C: 'latch, acknowledged'}
    for a, name, clear, keep, kind, vmask, _, _ in spec['allow']:
        if clear == keep == 0xFFFFFFFF:
            out.append('  %08x %-22s no case writes it; put back only%s' % (
                a, name, ', read back under %08x' % vmask))
            continue
        out.append('  %08x %-22s keep clear %08x keep set %08x  %s%s' % (
            a, name, clear, keep, kinds[kind],
            ', read back under %08x' % vmask if kind == KIND_STATE else ''))
    for n, (pin, fer, bit, mux, field) in sorted(t['pins'].items()):
        out.append('before every case: timer %d\'s pin %s must not be a function pin '
                   '(PORT_FER %08x bit %08x reads 0; PORT_MUX %08x recorded), else nothing runs'
                   % (n, pin, fer, bit, mux))
    out.append('interrupts off at most %d cycles at a time; a case at most %d cycles; armed '
               'cases only with every timer stopped' % (t['cli_cap'], t['case_cap']))
    if t.get('precheck'):
        names = {}
        for k, a in case_names(spec['tier']).items():
            if '_' in k:
                names.setdefault(a, k)
        out.append('armed, before any write: error 11 and nothing written unless %s' % ', '.join(
            '%s & %08x reads 0' % (names.get(a, '%08x' % a), m) for a, m in t['precheck']))
    if t.get('guard'):
        out.append('a write of EN to %s is refused (error 7, the case aborts into its restore) '
                   'unless the case itself wrote each of these %d words within its bounds, and '
                   'these with a nonzero value: %s' % (
                       ' or '.join(reg_name(a) for a in t['guard_on']), len(t['guard']),
                       ' '.join(n for n, nz in t['guard'].items() if nz)))
    if t.get('fill'):
        (lo, hi), (flo, fhi) = t['fill'], t['flush']
        out.append('fill writes RAM only in %08x-%08x (at most %d words), flush only in '
                   '%08x-%08x; the windows are scratch in the test OS\'s load region and are not '
                   'put back' % (lo, hi - 1, t['fill_max'], flo, fhi - 1))
    for k, c in enumerate(spec['cases']):
        out.append('case %2d %-18s timer %d  %s, at most %d records and %d cycles' % (
            k, c['name'], c['timer'], 'WRITES' if c['writes'] else 'reads only',
            c['max_records'], c['cycles']))
    return out


# --- The comparison -----------------------------------------------------------------------

def case_image(name, core, allow):
    """The case routine built with `allow`: (info, its bytes)."""
    info = build_cases(name, core, allow=allow)
    with open(os.path.join(BUILD, info_stem(name) + '.bin'), 'rb') as f:
        return info, f.read()


def case_spec(name, core='master', armed=False, only=None, path=None):
    """A case pass's spec (as pass_spec's): the tier's cases compiled with writes.tsv's list,
    the routine built with it. Unarmed (no owner's go) the plan holds only the cases that write
    nothing; armed, every case (or `only`), and each RUN carries the armed bit."""
    allow = case_allow(name, core)
    all_cases, _ = compile_cases(name, path=path, allow=allow)
    names = [c['name'] for c in all_cases]
    if only:
        bad = [n for n in only if n not in names]
        if bad:
            sys.exit('no case %s in %s' % (', '.join(bad), CASE_TIERS[name]['file']))
        pick = [n for n in names if n in only]
    else:
        pick = names
    writes = {c['name'] for c in all_cases if c['writes']}
    if not armed:
        if only and any(n in writes for n in pick):
            sys.exit('%s write registers: they run only with %s %s'
                     % (', '.join(n for n in pick if n in writes), OWNERS_GO, name))
        pick = [n for n in pick if n not in writes]
    cases, plan_data = compile_cases(name, path=path, allow=allow, only=set(pick))
    info, image = case_image(name, core, allow)
    blocks = case_blocks(cases)
    os.makedirs(BUILD, exist_ok=True)
    stem = os.path.join(BUILD, 'plan-%s-%s' % (core, name))
    with open(stem + '.bin', 'wb') as f:
        f.write(plan_data)
    print('build/plan-%s-%s.bin: %d cases (%s), %d bytes'
          % (core, name, len(cases), ' '.join(c['name'] for c in cases), len(plan_data)))
    return dict(name=name, info=info, image=image, blocks=blocks, plan=plan_data,
                rows=case_spec_rows(cases), flags=ARG_ARMED if armed else 0,
                plan_hash=hashlib.sha256(plan_data).hexdigest()[:16], allow=allow, clear=False,
                cases=cases, armed=armed, tier=name, skipped=[n for n in names if n not in pick])


# The emulator's settings for a case pass (design section 6): events at the end of a quarter
# microsecond, so a poll sees a timer event at most 25 SCLK0 counts late.
CASE_RUN_KEYS = ['quantum_ns = 250']


def selftest_cases(tier='case-timer'):
    """The case routine under `emu-xy cost call` (bare bus: the timer's registers are
    storage there, no device event fires and there is no WDOG0), against what it must refuse
    and keep. Test builds point the pin check and a few entries at RAM words (SELF_T):
      1 unarmed: a case that writes returns error 7 and writes nothing
      2 a WR in a case marked as writing nothing, armed: refused (not armed), nothing written
      3 armed, a write to a RAM word not on the list: refused; one with a kept-clear bit
        (OUTDIS cleared in the timer's CFG): refused; another timer's RUN_SET bit: refused
      4 the pin check: FER (a RAM word) with the pin's bit set: error 10, nothing written
      5 an exception (a misaligned MMR read, 0x20004002: exception 0x24) after a write: the
        case aborts, every register is put back (TMR7_PER read back 0)
      6 a latch that cannot be acknowledged (a RAM word listed as write-1-to-clear): the
        restore fails, the routine returns error 6 after its marker
      7 a poll's bound and the interrupts-off bound end the case (abort reasons 4 and 6)"""
    ok = True
    t = SELF_T
    allow = case_allow(tier)
    base = [(a, n, c, s, k, m, sv, r) for a, n, c, s, k, m, sv, r in allow]
    n = CASE_TIERS[tier]['timers'][0]           # the tier's timer (7 for case-timer)
    tb = 1 << n
    test_allow = base + [(t + 8, 'RAM W1C', ~tb & 0xFFFFFFFF, 0, KIND_W1C, tb, None, 'test')]
    reads = [(s, e) for s, e, _ in CASE_TIERS[tier]['reads']] + [(t, t + 0x1F),
                                                                  (0x20004000, 0x20004003)]
    pins_ok = CASE_TIERS[tier]['pins']
    info = build_cases(tier, allow=test_allow, reads=reads, stem='cases-selftest')
    pin_t = {n: ('test', t + 0x10, 1 << 4, t + 0x14, 0x300)}
    info_pin = build_cases(tier, allow=test_allow, pins=pin_t, reads=reads,
                           stem='cases-selftest-pin')

    def op(name, *args, step=0, flags=0):
        return [CASE_OPS[name][0] | flags << 8 | step << 16] + list(args)

    def plan(*cases):
        words, table = [], []
        for timer, cflags, ops in cases:
            table.append((len(words), timer, cflags))
            for k, o in enumerate(ops, 1):
                o = list(o)
                o[0] |= k << 16 if not o[0] >> 16 else 0
                words += o
        data = struct.pack('<5I', CASE_MAGIC, VERSION, CASE_MODE, len(table), len(words))
        data += b''.join(struct.pack('<3I', *x) for x in table)
        return data + b''.join(struct.pack('<I', w) for w in words)

    def run(label, inf, stem, data, arg, pokes, n=48):
        got = cost_run(stem, inf, arg, data, pokes, n, [(t, 8)])
        ret = got.get(RES_ADDR + 20, 0)
        recs = records(got) if got.get(RES_ADDR) == RES_MAGIC else []
        print('%s: returned %08x, %d records' % (label, ret, len(recs)))
        return got, ret, recs

    def check(what, cond):
        print('  %-60s %s' % (what, 'ok' if cond else 'FAILED'))
        return bool(cond)

    def abort_of(recs):
        a = [r for r in recs if r[3] == ST_ABORT]
        return (a[0][2], a[0][4]) if a else (None, None)

    def restores(recs):
        return {r[0]: r for r in recs if r[1] == RESTORE_STEP}
    pokes = [(t, 0x5A5A5A5A), (t + 8, 0), (t + 0x10, 0x10), (t + 0x14, 0)]
    cfg, per = tmr(n, 'CFG'), tmr(n, 'PER')
    pval = 0x1234
    core = 'first_check' in CASE_TIERS[tier]    # the core timer's tier: its own registers
    mdma = 'guard' in CASE_TIERS[tier]          # MDMA0's tier: its own registers and windows
    if mdma:
        per, pval = 0x2008C00C, 0x12            # DMA16_XCNT, inside its bounds
        refusals = (
            ('a RAM word, not on the list', [op('wr', t, 1)], RF_LIST),
            ('DMA16_ADDRSTART past its 4 KiB', [op('save', 0x2008C004),
                                                op('wr', 0x2008C004, MDMA_SRC + 0x1000)],
             RF_CLEAR),
            ('DMA17_CFG with WNR clear', [op('save', 0x2008D008),
                                          op('wr', 0x2008D008, 0x221)], RF_SET),
            ('DMA16_CFG with CADDR', [op('save', 0x2008C008), op('wr', 0x2008C008, 0x229)],
             RF_CLEAR),
            ('SEC0_SCTL55 with IEN', [op('save', 0x200049B8), op('wr', 0x200049B8, 0x5)],
             RF_CLEAR),
            ('DMA18_CFG (not on the list)', [op('wr', 0x200A0008, 0)], RF_LIST),
            ('a start before the guarded words are written',
             [op('save', 0x2008C008), op('wr', 0x2008C008, 0x221)], RF_GUARD),
            ('a fill in the results area', [op('fill', RES_ADDR + 0x1000, 4, 1, 1)], RF_LIST),
            ('a fill over the descriptor sets', [op('fill', MDMA_DESC, 4, 1, 1)], RF_LIST),
            ('a flush outside its window', [op('flush', RES_ADDR, 32)], RF_LIST))
    elif core:
        per = CORE_TIMER['TPERIOD']
        refusals = (
            ('a RAM word, not on the list', [op('wr', t, 1)], RF_LIST),
            ('TCNTL with bit 4 set', [op('save', CORE_TIMER['TCNTL']),
                                      op('wr', CORE_TIMER['TCNTL'], 0x13)], RF_CLEAR),
            ('ILAT with bit 7 besides bit 6', [op('wr', CORE_TIMER['ILAT'], 0xC0)], RF_CLEAR),
            ('IMASK (not on the list)', [op('wr', CORE_TIMER['IMASK'], 0x885F)], RF_LIST),
            ('TMR%d_CFG (not on the list)' % n, [op('wr', cfg, 0x083C)], RF_LIST),
            ('RUN_SET (not on the list)', [op('wr', TIMER0 + 8, 1 << n)], RF_LIST))
    else:
        refusals = (
            ('a RAM word, not on the list', [op('wr', t, 1)], RF_LIST),
            ('TMR%d_CFG with OUTDIS clear' % n, [op('save', cfg), op('wr', cfg, 0x003C)], RF_SET),
            ('TMR%d_CFG with CLKSEL set' % n, [op('save', cfg), op('wr', cfg, 0x093C)], RF_CLEAR),
            ('RUN_SET with timer %d\'s bit' % (n ^ 1),
             [op('wr', TIMER0 + 8, 1 << n | 1 << (n ^ 1))], RF_CLEAR),
            ('TIMER0_RUN (not on the list)', [op('wr', TIMER0 + 4, 1 << n)], RF_LIST))
    if tier == 'case-sec':
        sctl = 0x20004890
        refusals += (
            ('SEC0_RAISE of the test OS\'s source 77', [op('wr', 0x20004008, 77)], RF_CLEAR),
            ('SEC0_END of 77', [op('wr', 0x2000400C, 77)], RF_CLEAR),
            ('SEC0_SCTL18 with IEN', [op('save', sctl), op('wr', sctl, 0x5)], RF_CLEAR),
            ('SEC0_SCTL18 with FEN', [op('save', sctl), op('wr', sctl, 0x6)], RF_CLEAR),
            ('SEC0_SCTL18 with ERREN', [op('save', sctl), op('wr', sctl, 0x14)], RF_CLEAR),
            ('SEC0_SCTL18 with LOCK', [op('save', sctl), op('wr', sctl, 0x80000004)],
             RF_CLEAR),
            ('SEC0_SCTL77 (not on the list)', [op('wr', 0x20004A68, 0x405)], RF_LIST),
            ('SEC0_FCTL (not on the list)', [op('wr', 0x20004010, 0)], RF_LIST),
            ('SEC0_GCTL (not on the list)', [op('wr', 0x20004000, 1)], RF_LIST),
            ('SEC0_CCTL0 (not on the list)', [op('wr', 0x20004400, 1)], RF_LIST))

    # 1 unarmed
    data = plan((n, 1, [op('save', per), op('wr', per, pval), op('wr', t, 1), op('end')]))
    got, ret, recs = run('1 unarmed, a case that writes', info, 'cases-selftest', data,
                         ARG_EMPTY, pokes)
    ok &= check('error 7, no record', ret == ERR_BASE + 7 and not recs)
    ok &= check('the RAM word untouched', got.get(t) == 0x5A5A5A5A)
    # 2 a write in a case marked as writing nothing
    data = plan((n, 0, [op('wr', t, 1), op('end')]))
    got, ret, recs = run('2 armed bit, case marked read-only', info, 'cases-selftest', data,
                         ARG_EMPTY | ARG_ARMED, pokes)
    ok &= check('refused: not armed', abort_of(recs) == (A_REFUSED, RF_ARMED))
    ok &= check('no stop and no restore', not any(r[1] in (STOP_STEP, RESTORE_STEP)
                                                  for r in recs))
    ok &= check('the RAM word untouched', got.get(t) == 0x5A5A5A5A)
    # 3 refusals of the list and its masks
    for label, ops, why in refusals:
        data = plan((n, 1, ops + [op('end')]))
        got, ret, recs = run('3 armed, ' + label, info, 'cases-selftest', data,
                             ARG_EMPTY | ARG_ARMED, pokes)
        ok &= check('refused (%s)' % REFUSALS[why], abort_of(recs) == (A_REFUSED, why))
        ok &= check('stopped and restored, returned the records',
                    ret == len(recs) and any(r[1] == STOP_STEP and r[3] == ST_STOP
                                             for r in recs))
        ok &= check('the RAM word untouched', got.get(t) == 0x5A5A5A5A)
    # 4 the pin check
    data = plan((n, 1, [op('save', per), op('wr', per, pval), op('wr', t, 1), op('end')]))
    got, ret, recs = run('4 the pin\'s FER bit set', info_pin, 'cases-selftest-pin', data,
                         ARG_EMPTY | ARG_ARMED, pokes)
    ok &= check('error 10 after the pin record', ret == ERR_BASE + 10 and len(recs) == 1
                and recs[0][3] == ST_PIN and recs[0][4] == 0x10)
    ok &= check('the RAM word untouched', got.get(t) == 0x5A5A5A5A)
    # 5 an exception after a write
    data = plan((n, 1, [op('save', per), op('wr', per, pval), op('rd', per),
                        op('rd', 0x20004002), op('wr', t, 1), op('end')]))
    got, ret, recs = run('5 a misaligned read after a write', info, 'cases-selftest', data,
                         ARG_EMPTY | ARG_ARMED, pokes)
    reason, cause = abort_of(recs)
    ok &= check('aborted on the exception (cause %s)' % (cause if cause is None else
                                                          '%02x' % cause),
                reason == A_EXC and cause == 0x24)
    r = restores(recs).get(per)
    ok &= check('%s put back: saved 0, read back 0' % reg_name(per),
                r and r[3] == ST_RESTORE and r[4] == 0 and r[5] == 0)
    ok &= check('every kept register restored, the routine returned its records',
                ret == len(recs) and all(x[3] == ST_RESTORE for x in restores(recs).values()))
    ok &= check('nothing after the exception ran (the RAM word)', got.get(t) == 0x5A5A5A5A)
    # 6 a failed restore
    data = plan((n, 1, [op('wr', t + 8, tb), op('end')]))
    got, ret, recs = run('6 a latch that does not clear', info, 'cases-selftest', data,
                         ARG_EMPTY | ARG_ARMED, pokes)
    r = restores(recs).get(t + 8)
    ok &= check('error 6', ret == ERR_BASE + 6)
    ok &= check('its restore record says the read-back differs',
                r and r[3] == ST_RFAIL and r[2] == RS_VALUE and r[5] == tb)
    ok &= check('the rest were still put back and the marker written',
                restores(recs).get(per, (0, 0, 0, 0))[3] == ST_RESTORE
                and recs[-1][3] == ST_BLOCK)
    # 7 the bounds
    data = plan((n, 0, [op('poll', t, 0xFF, 0x01, 50000), op('end')]),
                (n, 0, [op('cli', 100000), op('wait', 1000000), op('sti'), op('end')]),
                (n, 0, [op('cli', 2000000), op('wait', 1000000), op('sti'), op('end')]),
                (n, 0, [op('poll', t, 0xFF, 0x01, 50000, flags=1), op('end')]))
    for k, (want, label) in enumerate(((A_TIMEOUT, 'a poll past its bound'),
                                       (A_CLI, 'a wait past cli 100000'),
                                       (A_CLI, 'a wait past cli 2000000 (capped)'),
                                       (None, 'a poll past its bound, go on'))):
        got, ret, recs = run('7 ' + label, info, 'cases-selftest', data, ARG_EMPTY | k,
                             pokes)
        reason, val = abort_of(recs)
        ok &= check('abort %s' % ABORTS.get(want, 'none'), reason == want)
        if want == A_CLI:
            cap = 100000 if k == 1 else CASE_TIERS[tier]['cli_cap']
            ok &= check('ended within %d cycles of its bound (%d)' % (2000, val),
                        cap <= val < cap + 2000)
        if want is None or want == A_TIMEOUT:
            p = [x for x in recs if x[3] == ST_TIMEOUT]
            ok &= check('the poll recorded timeout after %d reads' % (p[0][2] if p else -1),
                        p and p[0][2] > 1)
    if mdma:
        ok &= selftest_mdma(tier, info, op, plan, run, check, abort_of, pokes)
    return ok


def selftest_mdma(tier, info, op, plan, run, check, abort_of, pokes):
    """case-mdma0's own: 8 every guarded word written within its bounds, then a start goes
    through; one word out of them and the start is refused; 9 a fill writes its pattern and a
    flush runs; neither leaves its window."""
    ok = True
    n = CASE_TIERS[tier]['timers'][0]
    allow = case_allow(tier)
    g = CASE_TIERS[tier]['guard']
    sets = []
    for a, name, clear, keep, *_ in allow:
        if name in g:
            sets.append((a, keep | (1 if g[name] else 0)))
    saves = [op('save', a) for a, name, _, _, kind, *_ in allow if kind == KIND_STATE]
    good = saves + [op('wr', a, v) for a, v in sets]
    data = plan((n, 1, good + [op('wr', 0x2008C008, 0x221), op('end')]))
    got, ret, recs = run('8 every guarded word in bounds, then a start', info, 'cases-selftest',
                         data, ARG_EMPTY | ARG_ARMED, pokes, n=160)
    ok &= check('no abort, the start written', abort_of(recs) == (None, None) and any(
        r[0] == 0x2008C008 and r[3] == ST_WROTE and r[4] == 0x221 for r in recs))
    ok &= check('every register put back', ret == len(recs))
    bad = [o for o in good if not (o[0] & 0xFF == CASE_OPS['wr'][0] and o[1] == sets[1][0])]
    data = plan((n, 1, bad + [op('wr', 0x2008C008, 0x221), op('end')]))
    pk = pokes + [(sets[1][0], 0x40000000)]            # a wild word left in a descriptor
    got, ret, recs = run('8 one descriptor word not written (it holds 40000000)', info,
                         'cases-selftest', data, ARG_EMPTY | ARG_ARMED, pk, n=160)
    ok &= check('refused: %s' % REFUSALS[RF_GUARD], abort_of(recs) == (A_REFUSED, RF_GUARD))
    lo = CASE_TIERS[tier]['fill'][0]
    data = plan((n, 1, [op('fill', lo, 4, 0x03020100, 0x04040404),
                        op('flush', lo, 64), op('end')]))
    got, ret, recs = run('9 a fill and a flush', info, 'cases-selftest', data,
                         ARG_EMPTY | ARG_ARMED, pokes + [(lo + 16, 0x5A5A5A5A)])
    ok &= check('no abort', abort_of(recs) == (None, None))
    got = cost_run('cases-selftest', info, ARG_EMPTY | ARG_ARMED, data,
                   pokes + [(lo + 16, 0x5A5A5A5A)], 8, [(lo, 5)])
    ok &= check('the pattern, and the word after it untouched',
                [got.get(lo + 4 * k) for k in range(5)] ==
                [0x03020100, 0x07060504, 0x0B0A0908, 0x0F0E0D0C, 0x5A5A5A5A])
    return ok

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


KNOWN_SETTINGS = ('reference-compatible', 'hardware-true')


def known_setting(head):
    """The setting an emulator record ran under, for its known list: its `setting` header
    (`hardware-true`, emu-xy's default since 2026-12-20, or `reference-compatible` with the
    board's `[strict] hardware_true = false`). A record from before the header existed ran under
    the old default, reference-compatible, unless its `strict` header names `hardware_true=true`."""
    if head.get('setting'):
        return head['setting']
    return 'hardware-true' if 'hardware_true=true' in head.get('strict', '').split() \
        else 'reference-compatible'


def known_rows(path, setting=None):
    """The rows of a known list that hold under `setting` (None: all). A list may have a
    `setting` column: `reference-compatible` (an entry that exists only because of the reference
    boot emulator's readings, `--reference-compatible`), `hardware-true` (one that exists only
    with the hardware-true rules, the default), or empty for both."""
    rows = read_tsv(path) if path and os.path.exists(path) else []
    for r in rows:
        if r.get('setting', '') not in ('',) + KNOWN_SETTINGS:
            raise ValueError('%s: setting %r is not one of %s' % (path, r['setting'],
                                                                 ', '.join(KNOWN_SETTINGS)))
    return [r for r in rows if setting is None or r.get('setting', '') in ('', setting)]


def read_known(path, setting=None):
    """[((first, last, stride), width, kind, mask or None, reason, removes)] of a known.tsv, the
    entries that hold under `setting` (`known_rows`). An entry's addresses are one (`a`) or a
    range (`a-b`, every word; `a-b/s`, every s bytes)."""
    out = []
    for r in known_rows(path, setting):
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
    known = read_known(known_path, known_setting(eh))
    unlisted, stale = check_known(diffs, known)
    listed = set(map(id, diffs)) - set(map(id, unlisted))
    lines = ['# hw-sweep comparison', '',
             '- unit: %s (%s, %s, %s)' % (os.path.basename(unit_path), uh.get('side', '?'),
                                         uh.get('core', '?'), uh.get('point', '?')),
             '- emu: %s (%s, %s, %s, %s setting)' % (
                 os.path.basename(emu_path), eh.get('side', '?'), eh.get('core', '?'),
                 eh.get('point', '?'), known_setting(eh)),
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
    if up in MASK_PASSES:
        for side, path in (('unit', unit_path), ('emu', emu_path)):
            lines += ['## Mask facts, %s' % side, '', '```'] + \
                mask_facts_text(path).rstrip('\n').split('\n') + ['```', '']
    return '\n'.join(lines) + '\n', not unlisted and not stale


# --- Fixtures -----------------------------------------------------------------------------

def mask_records(src, dst, reads_path=None, compact=False):
    """Write `src` (a record file) to `dst` with reads.tsv's classes applied as a pass would
    apply them today: a row a `masked` range touches loses its value (`masked`, with `live` kept
    when the two reads differed), one a `skip` or `labelled` range touches becomes `skipped`; in
    a mask pass's file only the saved and restored values of a masked range go (`mask_hide`).
    For a unit's file whose values must not be committed, and for re-masking a file recorded
    before a range was added. With `compact`, runs of equal 32-bit rows are written as one
    `a-b` row (`compact_lines`). Returns the number of rows changed."""
    hdr_lines, rows = [], []
    core, mask_pass = 'master', False
    with open(src) as f:
        for line in f:
            line = line.rstrip('\n')
            if line.startswith('#') or line.startswith('addr\t') or not line:
                if line.startswith('# core '):
                    core = line.split()[2]
                if line.startswith('# pass '):
                    mask_pass = line.split()[2] in MASK_PASSES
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
        if mask_pass and c == 'masked':
            row = (a, n, p[2], p[3], p[4], cls)
            hid = mask_hide(cls_ranges, row)
            if hid != row:
                p[3], p[4], p[5] = hid[3], hid[4], ','.join(hid[5])
                changed += 1
        elif c == 'masked' and p[3] not in ('masked', 'skipped'):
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
    with open(dst, 'w', newline='\n') as f:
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
    lines = ['# Reset values of the %s\'s registers no device model gives a value: generated by'
             % hdr.get('core', 'master'),
             '# tools/hw-sweep/sweep.py reset-values from the read pass fixture, the emulator\'s',
             '# record file and hrm_registers.tsv; do not edit (docs/devices/measured.md).',
             '# Each is the HRM\'s reset value and what the unit read where the emulator read',
             '# plain storage (%s, %s; %s).'
             % (hdr.get('core', '?'), hdr.get('point', '?'), hdr.get('chain', '?')),
             'addr\twidth\tvalue\tname']
    lines += ['%08x\t%d\t%08x\t%s' % v for v in vals]
    with open(out, 'w', newline='\n') as f:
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
    with open(out, 'w', newline='\n') as f:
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
    The case routine (cases.S) too, with a simple timer (routine3):
      case_tier   the tier whose tables it holds (default case-timer)
      case_allow, case_pins, case_reads   its compiled-in tables, when not the tier's
    `ops` lists the opcodes received, `log` the frames as cdc.log lines, `writes` the register
    writes the modelled routines made."""

    def __init__(self, regs=None, drop=(), corrupt=(), hang=None, fault_reset=False,
                 runs=None, note=None, deny=None, late=(), faults=None, on_fault=None,
                 wfaults=None, wfault_once=None, ro=None, w1c=None, allow=None, clears=None,
                 case_tier='case-timer', case_allow=None, case_pins=None, case_reads=None,
                 slave=None):
        self.slave = slave          # a FakeMonitor standing for the slave (MON_BUS), or None
        self.mem = bytearray(LOAD_END - BASE)
        self.regs = dict(regs or {})
        self.faults, self.on_fault = dict(faults or {}), on_fault
        self.wfaults, self.wfault_once = dict(wfaults or {}), dict(wfault_once or {})
        self.ro, self.w1c = dict(ro or {}), dict(w1c or {})
        self.allow = allow
        self.clears = clears if clears is not None else STATUS_CLEAR
        self.seqstat, self.writes = 0, []
        self.case_tier, self.case_allow = case_tier, case_allow
        self.case_pins, self.case_reads = case_pins, case_reads
        self.cyc, self.tmr = 0, None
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
        with open(path, 'w', newline='\n') as f:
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
        if op == MON_BUS and self.slave is not None:
            return b'\0' + self.slave.bus(p[1:])
        if op == MON_LAST:
            if self.note is None:
                return b'\0'
            r = b'\0' + struct.pack('<3I', *self.note)
            if len(p) >= 2 and p[1]:
                self.note = None
            return r
        return b'\2'

    # the slave's side of the bridge (src/board/boot/slave.c, testos_row), when this stands
    # for the slave: each session of a MON_BUS program answers as the slave's server does
    def bus(self, program):
        """mon_bus()'s output for a program of slave sessions (bus_sessions' form), as the
        slave's server (src/board/boot/slave.c, testos_row) would answer each. PEEK reads what
        opxy_testos_mem_ok allows, else 0xDEADBEEF; POKE writes only the load region here; SRUN
        runs the modelled read routine. A routine that never returns (`hang`, `runs`) leaves
        the slave dead: no session is answered after it (the ready line never falls for a
        reply), as on a unit until the power switch; so does a PEEK of an address in `faults`
        (the server's load raises an exception, and the slave's fault handler idles)."""
        out = bytearray()
        for cmd, a0, a1, reply_us in bus_sessions(program):
            w1 = None
            if not self.dead:
                self.ops.append(cmd)
                if cmd == S_PEEK and a0 in self.faults:
                    self.dead = True        # no handler of its own: the slave's fault handler
                elif cmd == S_PEEK:
                    ok = (BASE <= a0 < LOAD_END or 0x1FC00000 <= a0 < 0x30000000) \
                        and not 0x20075000 <= a0 < 0x20076000
                    w1 = self.word(a0) if ok else 0xDEADBEEF
                elif cmd == S_POKE:
                    if BASE <= a0 < LOAD_END:
                        self.put(a0, a1)
                        w1 = 0
                    else:
                        w1 = 0xDEADBEEF
                elif cmd == S_SRUN:
                    if a0 & 1 or not BASE <= a0 < LOAD_END - 0x100:
                        w1 = 0xDEADBEEF
                    else:
                        w1 = self.routine(a1)
                        if w1 is None:
                            self.dead = True
                        else:
                            self.put(RES_ADDR + 20, w1)
            if w1 is None:
                # select, send, no rise after the request, select, no fall for the reply,
                # select, eight bytes of nothing, no rise, select
                out += bytes([1, 1, 0]) + struct.pack('<I', RISE_US) + bytes([1, 0]) \
                    + struct.pack('<I', reply_us) + bytes([1, 1]) + b'\xff' * 8 \
                    + bytes([0]) + struct.pack('<I', RISE_US) + bytes([1])
            else:
                out += bytes([1, 1, 1]) + struct.pack('<I', 20) + bytes([1, 1]) \
                    + struct.pack('<I', 40) + bytes([1, 1]) + struct.pack('<II', cmd, w1) \
                    + bytes([1]) + struct.pack('<I', 3) + bytes([1])
        return bytes(out + b'\x01')            # c0: SPI0's reset after the receive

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
        if magic == CASE_MAGIC and version == VERSION:
            return self.routine3(arg)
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


    # the case routine (cases.S), with a simple timer 7
    def routine3(self, arg):
        """cases.S on the plan in this memory, with the tier's compiled-in tables (or
        `case_allow`, `case_pins`, `case_reads`) and a simple TIMER0 timer: CNT counts SCLK0
        (a quarter of the fake CYCLES) from 1 to PER, DATA_ILAT latches timer 7's request by
        IRQMODE when unmasked, a single pulse ends at DLY + WID and clears its RUN bit, and every
        stop is abrupt. Reads cost 47 cycles, writes 22, as on the unit."""
        block = arg & 0xFFFF
        q = PLAN_ADDR - BASE
        _, _, mode, count, nwords = struct.unpack_from('<5I', self.mem, q)
        if mode != CASE_MODE:
            return ERR_BASE + 8
        if block >= count:
            return ERR_BASE + 2
        fctl, sctl = self.word(SEC_FCTL), self.word(SEC_SCTL7)
        self.put(RES_ADDR + 24, fctl, sctl)
        if fctl & FCTL_EN and fctl & FCTL_SREN and sctl & SCTL_FEN:
            return ERR_BASE + 3
        first, timer, cflags = struct.unpack_from('<3I', self.mem, q + 20 + 12 * block)
        words = struct.unpack_from('<%dI' % nwords, self.mem, q + 20 + 12 * count)
        if cflags & 1 and not arg & ARG_ARMED:
            return ERR_BASE + 7
        armed = bool(cflags & 1)
        if self.runs is not None:
            n = self.runs.get(block, 2)
            if n is None or n >= ERR_BASE:
                return n
            recs = [[0, 0, 0, ST_OK, 0, 0] for _ in range(n - 1)]
            recs.append([block, n - 1, 0, ST_BLOCK, 0, 0])
            return self.store(recs)
        tier = self.case_tier
        allow = self.case_allow if self.case_allow is not None else case_allow(tier)
        pins = self.case_pins if self.case_pins is not None else CASE_TIERS[tier]['pins']
        reads = self.case_reads if self.case_reads is not None else [
            (s, e) for s, e, _ in CASE_TIERS[tier]['reads']]
        t = CASE_TIERS[tier]
        by = {a[0]: a for a in allow}
        tbit = 1 << (timer & 7)
        recs = []
        v = dict(step=0, t0=0, cli=None, abort=0, aa=0, av=0)
        fullstop = []

        def rec(a, info, v1, v2=None):
            recs.append([a, info >> 16, (info >> 8) & 0xFF, info & 0xFF, v1,
                         self.cyc - v['t0'] if v2 is None else v2])

        def put(a, step, aux, st, v1):
            recs.append([a, step, aux, st, v1, self.cyc - v['t0']])

        def fail(reason, a=0, val=0):
            v['abort'], v['aa'], v['av'] = reason, a, val
            return False

        def bounds():
            if self.cyc - v['t0'] >= t['case_cap']:
                return fail(A_CASE, 0, self.cyc - v['t0'])
            if v['cli'] is not None and self.cyc - v['cli'][0] >= v['cli'][1]:
                return fail(A_CLI, 0, self.cyc - v['cli'][0])
            return True

        def readable(a):
            if 0x20075000 <= a <= 0x20075FFF or 0x40000000 <= a <= 0x4FFFFFFF:
                return False
            if any(s <= a <= e for s, e in self.deny):
                return False
            return any(s <= a <= e for s, e in reads)

        def rd(a):
            self.cyc += 47
            if not readable(a):
                return fail(A_READ, a), 0
            try:
                return True, self.timer_rd(a)
            except FakeMonitor.Fault as e:
                return fail(A_EXC, a, e.cause), 0

        def wr(a, val, restore=False):
            self.cyc += 22
            if not armed:
                return fail(A_REFUSED, a, RF_ARMED)
            ent = by.get(a)
            if ent is None:
                return fail(A_REFUSED, a, RF_LIST)
            if not restore:
                if val & ent[2]:
                    return fail(A_REFUSED, a, RF_CLEAR)
                if val & ent[3] != ent[3]:
                    return fail(A_REFUSED, a, RF_SET)
                if val & 1 and a in t.get('guard_on', ()):
                    for g, gname, gclear, gset, *_ in allow:
                        if gname not in t['guard']:
                            continue
                        good, gv = rd(g)
                        gclear, gset = guard_bounds(t, gname, gclear, gset, a,
                                                    lambda c: rd(c)[1])
                        if not good or gv & gclear or gv & gset != gset or (
                                t['guard'][gname] and not gv):
                            return fail(A_REFUSED, a, RF_GUARD)
            if 0x20075000 <= a <= 0x20075FFF or 0x40000000 <= a <= 0x4FFFFFFF or any(
                    s <= a <= e for s, e in self.deny):
                return fail(A_REFUSED, a, RF_DENY)
            try:
                self.timer_wr(a, val)
            except FakeMonitor.Fault as e:
                return fail(A_EXC, a, e.cause)
            return True

        pin = pins.get(timer)
        if pin is None:
            return ERR_BASE + 9
        _, fer_a, fer_bit, mux_a, _ = pin
        ok1, fer = rd(fer_a)
        ok2, mux = rd(mux_a)
        if not (ok1 and ok2):
            return ERR_BASE + 12
        put(fer_a, PIN_STEP, 0, ST_PIN, fer)
        recs[-1][5] = mux
        if fer & fer_bit:
            return self.store(recs, ERR_BASE + 10)
        saved = {}
        if armed:
            ok, run = rd(TIMER0 + 4)
            if not ok:
                return self.store(recs, ERR_BASE + 12)
            if run:
                return self.store(recs, ERR_BASE + 11)
            for n in range(8):
                if n == timer:
                    continue
                ok, c = rd(tmr(n, 'CFG'))
                if not ok:
                    return self.store(recs, ERR_BASE + 12)
                if c & 0x7000:
                    return self.store(recs, ERR_BASE + 11)
            for a, m in CASE_TIERS[tier].get('precheck', ()):
                ok, c = rd(a)
                if not ok:
                    return self.store(recs, ERR_BASE + 12)
                if c & m:
                    return self.store(recs, ERR_BASE + 11)
            for a, _, _, _, kind, _, _, _ in allow:
                if kind != KIND_ACTION:
                    ok, val = rd(a)
                    if not ok:
                        return self.store(recs, ERR_BASE + 12)
                    saved[a] = val
        v['t0'] = self.cyc
        pc = first
        loops = []
        done = False
        while not done:
            if not bounds():
                break
            w = words[pc]
            pc += 1
            op, flags, v['step'] = w & 0xFF, (w >> 8) & 0xFF, w >> 16
            step = v['step']
            ok = True
            self.cyc += 10
            if op == 1:
                a = words[pc]
                pc += 1
                ok, val = rd(a)
                if ok:
                    put(a, step, 0, ST_OK, val)
            elif op == 2:
                a, val = words[pc:pc + 2]
                pc += 2
                ok = wr(a, val)
                if ok:
                    put(a, step, 0, ST_WROTE, val)
            elif op == 3:
                a, n, gap = words[pc:pc + 3]
                pc += 3
                for k in range(n):
                    ok, val = rd(a)
                    if not ok:
                        break
                    put(a, step, 0, ST_OK, val)
                    if k < n - 1:
                        end = self.cyc + gap
                        while ok and self.cyc < end:
                            ok = bounds()
                            self.cyc += 10
                        if not ok:
                            break
            elif op == 4:
                a, mask, want, most = words[pc:pc + 4]
                pc += 4
                t1, n, st = self.cyc, 0, ST_TIMEOUT
                while True:
                    ok = bounds()
                    if not ok:
                        break
                    ok, val = rd(a)
                    if not ok:
                        break
                    n += 1
                    if val & mask == want:
                        st = ST_OK
                        break
                    self.cyc += 10
                    if self.cyc - t1 >= most:
                        break
                if ok:
                    put(a, step, min(n, 255), st, val)
                    if st == ST_TIMEOUT and not flags & 1:
                        ok = fail(A_TIMEOUT, a, val)
            elif op == 5:
                end = self.cyc + words[pc]
                pc += 1
                while ok and self.cyc < end:
                    ok = bounds()
                    self.cyc += 10
            elif op == 6:
                put(0, step, 0, ST_OK, self.cyc - v['t0'])
            elif op == 7:
                most = min(words[pc], t['cli_cap'])
                pc += 1
                if v['cli'] is not None:
                    ok = fail(A_BADOP)
                else:
                    v['cli'] = (self.cyc, most)
            elif op == 8:
                if v['cli'] is None:
                    ok = fail(A_BADOP)
                else:
                    put(0, step, 0, ST_OK, self.cyc - v['cli'][0])
                    v['cli'] = None
            elif op == 9:
                n = words[pc]
                pc += 1
                if n == 0 or len(loops) == 2:
                    ok = fail(A_BADOP)
                else:
                    loops.append([n, pc])
            elif op == 10:
                if not loops:
                    ok = fail(A_BADOP)
                else:
                    loops[-1][0] -= 1
                    if loops[-1][0]:
                        pc = loops[-1][1]
                    else:
                        loops.pop()
            elif op == 11:
                a, mask, want = words[pc:pc + 3]
                pc += 3
                ok, val = rd(a)
                if ok:
                    good = val & mask == want
                    put(a, step, 0, ST_OK if good else ST_CHECK, val)
                    if not good:
                        ok = fail(A_CHECK, a, val)
            elif op == 12:
                a = words[pc]
                pc += 1
                ent = by.get(a)
                if not armed:
                    ok = fail(A_REFUSED, a, RF_ARMED)
                elif ent is None or ent[4] == KIND_ACTION:
                    ok = fail(A_REFUSED, a, RF_SAVE)
                else:
                    ok, val = rd(a)
                    if ok:
                        put(a, step, 0, ST_SAVED, val)
            elif op == 13:
                done = True
            elif op == 14 and 'fill' in t:
                a, n, seed, inc = words[pc:pc + 4]
                pc += 4
                lo, hi = t['fill']
                if not armed:
                    ok = fail(A_REFUSED, a, RF_ARMED)
                elif a % 4 or a < lo or not 0 < n <= t['fill_max'] or a + 4 * n > hi:
                    ok = fail(A_REFUSED, a, RF_LIST)
                else:
                    for k in range(n):
                        self.regs[a + 4 * k] = (seed + k * inc) & 0xFFFFFFFF
                    self.cyc += 4 * n
                    put(a, step, 0, ST_WROTE, n)
            elif op == 15 and 'flush' in t:
                a, n = words[pc:pc + 2]
                pc += 2
                lo, hi = t['flush']
                if a < lo or not 0 < n <= hi - lo or a + n > hi:
                    ok = fail(A_REFUSED, a, RF_LIST)
                else:
                    self.cyc += 12 * (n // 32 + 1)
                    put(a, step, 0, ST_OK, n)
            else:
                ok = fail(A_BADOP)
            if not ok:
                break
        if v['abort'] and v['abort'] != A_FULL:
            put(v['aa'], v['step'], v['abort'], ST_ABORT, v['av'])
        v['cli'] = None
        rfail = False
        if armed:
            v['step'] = 0
            run = 0
            ok = wr(TIMER0 + 0x14, tbit) and wr(TIMER0 + 0xC, tbit)
            what = 0 if ok else v['abort']
            if ok:
                for _ in range(t['stop_reads']):
                    ok, run = rd(TIMER0 + 4)
                    if not ok or not run & tbit:
                        break
                if not ok:
                    what = v['abort']
                elif run & tbit:
                    what = RS_VALUE
            if what:
                rfail = True
                recs.append([TIMER0 + 4, STOP_STEP, what, ST_RFAIL, run if ok else 0,
                             run if ok else 0])
            else:
                recs.append([TIMER0 + 4, STOP_STEP, 0, ST_STOP, run, run])
            for a, _, _, _, kind, vmask, _, _ in reversed(allow):
                if kind == KIND_ACTION:
                    continue
                kept = saved[a]
                want = kept
                ok = True
                if kind == KIND_W1C:
                    want = 0
                    ok, cur = rd(a)
                    if ok and cur & vmask:
                        ok = wr(a, cur & vmask if t.get('ack') == 'mask' else tbit)
                else:
                    ok = wr(a, kept, restore=True)
                back = 0
                if ok:
                    ok, back = rd(a)
                if not ok:
                    rfail = True
                    recs.append([a, RESTORE_STEP, v['abort'], ST_RFAIL, kept, 0])
                elif (back ^ want) & vmask:
                    rfail = True
                    recs.append([a, RESTORE_STEP, RS_VALUE, ST_RFAIL, kept, back])
                else:
                    recs.append([a, RESTORE_STEP, 0, ST_RESTORE, kept, back])
        recs.append([block, len(recs), 0, ST_BLOCK, v['abort'], self.cyc - v['t0']])
        return self.store(recs, ERR_BASE + 6 if rfail else None)

    def timer_now(self):
        """Timer 7's model brought up to the fake CYCLES: its request latched per IRQMODE, a
        single pulse ended."""
        tm = self.tmr
        if tm is None:
            return
        n = tm['n']
        bit = 1 << n
        sclk = (self.cyc - tm['start']) // 4
        cfg = self.regs.get(tmr(n, 'CFG'), 0)
        mode, irq = cfg & 0xF, (cfg >> 4) & 3
        per, wid, dly = tm['per'], tm['wid'], tm['dly']
        if mode == 13:
            events = [dly] if irq == 1 else [dly + wid] if irq == 2 else []
            if sclk >= dly + wid:
                self.regs[TIMER0 + 4] = self.regs.get(TIMER0 + 4, 0) & ~bit
                self.tmr = None
        else:
            first = {1: dly, 2: dly + wid}.get(irq, per)
            events = [first + k * per for k in range(0, (sclk // max(per, 1)) + 2)] \
                if per else []
        if any(tm['seen'] < e <= sclk for e in events):
            if not self.regs.get(TIMER0 + 0x1C, 0xFF) & bit:
                self.regs[TIMER0 + 0x2C] = self.regs.get(TIMER0 + 0x2C, 0) | bit
        tm['seen'] = sclk
        if self.tmr is not None:
            self.regs[tmr(n, 'CNT')] = 1 + sclk % per if per else 1

    def timer_rd(self, a):
        if TIMER0 <= a < TIMER0 + 0x200:
            self.timer_now()
        return self.rd(a)

    def timer_wr(self, a, val):
        self.timer_now()
        if self.case_tier == 'case-mdma0':
            self.mdma_wr(a, val)
            return
        if self.case_tier == 'case-sec' and 0x20004000 <= a < 0x20005000:
            self.sec_wr(a, val)
            return
        if a == CORE_TIMER['ILAT']:
            # write 1 to clear, as in supervisor mode (PRM); nothing counts in the stand-in
            self.writes.append((a, val))
            self.regs[a] = self.regs.get(a, 0) & ~val
            return
        if a == TIMER0 + 0x8 or a == TIMER0 + 0xC or a == TIMER0 + 0x2C or a == TIMER0 + 0x30:
            # RUN_SET, RUN_CLR and the latches act on bits; nothing is stored
            once = self.wfault_once.pop(a, None)
            cause = self.wfaults.get(a, once)
            if cause is not None:
                self.seqstat = (self.seqstat & ~0x3F) | cause
                raise FakeMonitor.Fault(cause)
            self.writes.append((a, val))
            if a in (TIMER0 + 0x2C, TIMER0 + 0x30):
                ro = self.ro.get(a, 0)
                self.regs[a] = self.regs.get(a, 0) & ~(val & ~ro)
                return
            run = self.regs.get(TIMER0 + 4, 0)
            for n in range(8):
                if not val & 1 << n:
                    continue
                if a == TIMER0 + 0x8 and not run & 1 << n:
                    run |= 1 << n
                    self.tmr = dict(n=n, start=self.cyc, seen=0,
                                    per=self.regs.get(tmr(n, 'PER'), 0),
                                    wid=self.regs.get(tmr(n, 'WID'), 0),
                                    dly=self.regs.get(tmr(n, 'DLY'), 0))
                    self.regs[tmr(n, 'CNT')] = 1
                elif a == TIMER0 + 0xC:
                    run &= ~(1 << n)
                    if self.tmr and self.tmr['n'] == n:
                        self.tmr = None
            self.regs[TIMER0 + 4] = run
            return
        if a in (TIMER0 + 0x14, TIMER0 + 0x18):
            self.writes.append((a, val))
            s = self.regs.get(TIMER0 + 0x10, 0)
            self.regs[TIMER0 + 0x10] = s | val if a == TIMER0 + 0x14 else s & ~val
            return
        self.wr(a, val)

    def sec_wr(self, a, val):
        """case-sec's SEC0 in the stand-in, as the manual reads: SEC0_RAISE sets the source's
        PND whatever its SEN (Table 8-25), SEC0_END clears its ACT (Table 8-12), SSTAT's PND,
        ACT and ERR clear on a write of 1 (Table 8-27); RAISE, END and SCTL read back as
        written. No timer input reaches it."""
        self.writes.append((a, val))
        sid = val & 0xFF
        if a == 0x20004008:
            st = 0x20004804 + 8 * sid
            self.regs[st] = self.regs.get(st, 0) | 0x100
        elif a == 0x2000400C:
            st = 0x20004804 + 8 * sid
            self.regs[st] = self.regs.get(st, 0) & ~0x200
        elif a >= 0x20004800 and a & 4:
            self.regs[a] = self.regs.get(a, 0) & ~(val & 0x302)
            return
        self.regs[a] = val

    def mdma_wr(self, a, val):
        """MDMA0's stand-in: the latches write-1-to-clear; a CFG write with EN in a descriptor
        flow fetches the channel's set at once (list from DSCPTR_NXT, array from DSCPTR_CUR,
        DSCPTR_CUR left past it, as the unit's M7 and M8 showed); a CFG write that leaves both
        channels enabled runs the stream at once (register mode, 1-D or 2-D, or the fetched
        set), sets IRQDONE where INT asks and the SEC source's pending where SEN is set. No
        error, no timing."""
        self.writes.append((a, val))
        w1c = {0x2008C030: 0x7, 0x2008D030: 0x7, 0x200049B4: 0x302, 0x200049BC: 0x302}
        if a in w1c:
            self.regs[a] = self.regs.get(a, 0) & ~(val & w1c[a])
            return
        self.regs[a] = val
        if a not in (0x2008C008, 0x2008D008) or not (val & 1):
            return
        base = a - 8
        flow, nd = (val >> 12) & 7, (val >> 16) & 7
        if flow in (4, 5):
            order = MDMA_LIST if flow == 4 else MDMA_ARRAY
            cur = self.regs.get(base + (0 if flow == 4 else 0x24), 0)
            offs = {'NXT': 0, 'ADDR': 4, 'CFG': 8, 'XCNT': 0xC, 'XMOD': 0x10,
                    'YCNT': 0x14, 'YMOD': 0x18}
            for k in range(min(nd + 1, len(order))):
                self.regs[base + offs[order[k]]] = self.value(cur + 4 * k, 4)
            self.regs[base + 0x24] = cur + 4 * min(nd + 1, len(order))
        if not (self.regs.get(0x2008C008, 0) & 1 and self.regs.get(0x2008D008, 0) & 1):
            return
        walks = []
        for base in (0x2008C000, 0x2008D000):
            g = lambda off: self.regs.get(base + off, 0)
            cfg = g(8)
            size = 1 << ((cfg >> 8) & 7)
            xc, xm, yc, ym = g(0xC), g(0x10), g(0x14), g(0x18)
            rows = yc if cfg & (1 << 26) else 1
            addrs, p = [], g(4)
            for r in range(rows):
                for k in range(xc):
                    addrs.append(p)
                    p += xm if k < xc - 1 or r == rows - 1 else ym
            walks.append((base, cfg, size, addrs, p))
        (_, _, ssize, saddr, _), (_, _, dsize, daddr, _) = walks
        data = [self.byte(x + k) for x in saddr for k in range(ssize)]
        k = 0
        for x in daddr:
            for j in range(dsize):
                if k < len(data):
                    self.set_byte(x + j, data[k])
                k += 1
        for (base, cfg, _, addrs, p), sid in zip(walks, (54, 55)):
            done = 1 if (cfg >> 20) & 3 else 0
            self.regs[base + 0x30] = 0x6000 | done
            self.regs[base + 0x2C] = p
            self.regs[base + 0x34] = 0
            if done and self.regs.get(0x20004800 + 8 * sid, 0) & 4:
                self.regs[0x20004804 + 8 * sid] = self.regs.get(0x20004804 + 8 * sid, 0) | 0x100

    def byte(self, a):
        return (self.value(a & ~3, 4) >> 8 * (a & 3)) & 0xFF

    def set_byte(self, a, v):
        w = self.value(a & ~3, 4)
        sh = 8 * (a & 3)
        self.regs[a & ~3] = (w & ~(0xFF << sh) | v << sh) & 0xFFFFFFFF


def case_regs():
    """The registers a case pass reads, with the values the unit's read pass saw: the
    stand-in monitor's starting point for the case routine."""
    r = {TIMER0 + 0x1C: 0xFF, TIMER0 + 0x20: 0xFF, TIMER0 + 0x24: 0xFF,
         0x20040000: 0x4040, 0x20040030: 0x30002000, 0x20046004: 0x0BEBC200,
         CORE_TIMER['IMASK']: 0x881F, CORE_TIMER['IPEND']: 0x8000, CORE_TIMER['ILAT']: 0,
         0x2008C030: 0x6000, 0x2008D030: 0x6000,
         # SEC0 as the unit's read pass saw it: GCTL, END, CCTL0, CPND0, CACT0, CPMSK0, CPLVL0,
         # and the test OS's sources 3, 48, 77 and 78
         0x20004000: 1, 0x2000400C: 0x4D, 0x20004400: 1, 0x20004408: 0x44D, 0x2000440C: 0x44D,
         0x20004410: 0xFF, 0x20004418: 7, 0x20004818: 5, 0x20004980: 0x305, 0x20004A68: 0x405,
         0x20004A70: 0x405}
    r.update((CORE_TIMER[k], 0) for k in ('TCNTL', 'TPERIOD', 'TSCALE', 'TCOUNT'))
    for n in range(8):
        r[tmr(n, 'CNT')] = 1
    return r


def fake_for(spec, **kw):
    """The stand-in monitor for a pass's dry run or the emulator session's guess."""
    if spec and spec.get('core') == 'slave':
        runs = kw.pop('runs', None)
        return FakeMonitor(slave=FakeMonitor(runs=runs, deny=deny_ranges('slave')), **kw)
    if spec and spec['name'] in CASE_TIERS:
        return FakeMonitor(regs=case_regs(), case_tier=spec['name'], case_allow=spec['allow'],
                           **kw)
    return FakeMonitor(allow=spec and spec['allow'], **kw)


def describe(p):
    """A request in words, for the session log."""
    if p[0] == MON_READ:
        a, k = struct.unpack('<IB', p[1:6])
        return 'READ %08x x%d' % (a, k)
    if p[0] == MON_BUS:
        try:
            ss = bus_sessions(p[1:])
        except ValueError:
            return 'BUS (not a slave session program)'
        return 'BUS %s %08x x%d' % (S_NAMES.get(ss[0][0], ss[0][0]), ss[0][1], len(ss))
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
        retry = getattr(self.link, 'retry', False) and self.retryable(payload)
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

    def retryable(self, payload):
        """Whether a request changes nothing in the unit, so it may be sent again."""
        return payload[0] in (MON_PING, MON_READ) or payload == bytes([MON_LAST, 0])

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
        with open(tmp, 'w', newline='\n') as f:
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
        most = 2 * probes_n + 1 if self.pass_ in MASK_PASSES else probes_n + 1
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
            errors = {**ROUTINE_ERRORS, **CASE_ERRORS} if self.pass_ in CASE_TIERS \
                else ROUTINE_ERRORS
            why = errors.get(ret - ERR_BASE, 'error %#x' % ret)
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
            if self.pass_ in CASE_TIERS:
                bad = [r for r in body if r[1] in (STOP_STEP, RESTORE_STEP) and r[3] == ST_RFAIL]
                detail = '; '.join(
                    '%s %s: %s' % (reg_name(a), 'stop' if step == STOP_STEP else 'restore',
                                   'saved %08x, read back %08x' % (v1, v2) if aux == RS_VALUE
                                   else ABORTS.get(aux, aux))
                    for a, step, aux, st, v1, v2 in bad) or 'no failed record came back'
                body = []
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
        if self.pass_ in CASE_TIERS:
            # a case's records: its marker counts them, at most what the compiler allowed
            ok = (recs and recs[-1][3] == ST_BLOCK and recs[-1][0] == i
                  and recs[-1][1] == len(body) and len(body) <= probes_n
                  and all(r[3] != ST_BLOCK for r in body))
        else:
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


def mask_pass_of(pass_, tier, go):
    """The pass `--pass` names with `--tier` and the owner's go: `--pass mask` is tier 1, or
    the tier `--tier` or the go names (mask-2 for tier 2); a go for another tier than --tier's
    stops here, before anything is built or opened."""
    if pass_ != 'mask':
        if tier is not None:
            sys.exit('--tier is for --pass mask')
        return pass_
    if tier is None and go in MASK_PASSES.values():
        tier = go
    tier = tier or '1'
    if go is not None and go != tier:
        sys.exit('%s %s, but the pass is tier %s: nothing was built or opened'
                 % (OWNERS_GO, go, tier))
    return next(n for n, t in MASK_PASSES.items() if t == tier)   # mask-2, not mask-bits


def unit(a):
    """`sweep.py unit`: a pass on a unit, closed loop, or --dry-run. The mask pass prints every
    register it will write before anything else, and opens the device only with the owner's go
    for its tier (OWNERS_GO)."""
    p = getattr(a, 'pass_', None) or 'read'
    go = getattr(a, 'owners_go', None)
    if p in CASE_TIERS:
        if go is not None and go != p:
            print('%s %s: this is the %s pass; its go names %s. Nothing was opened'
                  % (OWNERS_GO, go, p, p), file=sys.stderr)
            return 2
        only = [x for x in (getattr(a, 'cases', None) or '').split(',') if x] or None
        full = case_spec(p, armed=True, only=only)
        for line in case_lines(full):
            print(line)
        writers = [c['name'] for c in full['cases'] if c['writes']]
        if go != p and only and writers:
            print('%s write registers: they run only with %s %s; nothing was opened'
                  % (', '.join(writers), OWNERS_GO, p), file=sys.stderr)
            return 2
        spec = full if go == p else case_spec(p, armed=False, only=only)
        if not spec['cases']:
            print('no case of %s runs without %s %s (each one writes); nothing was opened'
                  % (', '.join(only or []), OWNERS_GO, p), file=sys.stderr)
            return 2
        if go != p:
            print('without %s %s only the cases that write nothing run (%s), unarmed: the '
                  'routine writes no register. Left out: %s'
                  % (OWNERS_GO, p, ' '.join(c['name'] for c in spec['cases']),
                     ' '.join(spec['skipped']) or 'none'))
        else:
            print('ARMED (%s %s): the routine may write the registers above, each RUN one case: '
                  '%s' % (OWNERS_GO, p, ' '.join(c['name'] for c in spec['cases'])))
        print('pass %s: routine %s.bin (sha256 %s), plan %s, %d RUNs'
              % (p, info_stem(p), spec['info']['sha'], spec['plan_hash'], len(spec['blocks'])))
        info, image, blocks, plan_data = spec['info'], spec['image'], spec['blocks'], spec['plan']
    elif p == 'read':
        info, image, blocks, plan_data = built()
        spec = dict(name='read', rows=rows_from, flags=0, allow=None)
    else:
        spec = pass_spec(p, records=getattr(a, 'records', None),
                         clear=getattr(a, 'clear_status', False))
        info, image, blocks, plan_data = spec['info'], spec['image'], spec['blocks'], spec['plan']
        for line in pass_lines(spec):
            print(line)
    if p in MASK_PASSES and not a.dry_run and getattr(a, 'owners_go', None) != MASK_PASSES[p]:
        t = MASK_PASSES[p]
        print('the mask pass WRITES the registers above (tier %s). It opens the unit only with %s '
              '%s, given when the owner has said go for tier %s in this session; nothing was '
              'opened' % (t, OWNERS_GO, t, t), file=sys.stderr)
        return 2
    sfx = '' if p == 'read' else '-' + p
    if p in CASE_TIERS and not spec['armed']:
        sfx += '-unarmed'             # its plan differs: a session of its own
    sdir = a.session or os.path.join(BUILD, 'unit-session' + sfx)
    out = a.out or os.path.join(BUILD, 'unit-master-p2-%s.tsv' % (p + sfx[len(p) + 1:]
                                                                  if p != 'read' else p))
    meta = with_pass(unit_meta(info, a.bootloader, a.testos, a.unit_label),
                     spec if p != 'read' else None)
    kw = dict(pass_=p, rows=spec['rows'], flags=spec['flags'])
    if a.first_block_only and p not in ('read', 'dense'):
        sys.exit('--first-block-only is for the read and dense passes')
    first_case = getattr(a, 'first_case_only', False)
    if first_case and p not in CASE_TIERS:
        sys.exit('--first-case-only is for the case passes')
    if a.dry_run:
        # Nothing is opened: the replies come from the fake monitor, so the reads after each
        # RUN are sized by its made-up records, not by what a unit would return.
        import tempfile
        n = [0]

        def echo(what, payload):
            n[0] += 1
            print('%5d %-8s %s' % (n[0], what, frame(payload, n[0]).hex()))
        with tempfile.TemporaryDirectory() as d:
            s = Session(ChannelLink(fake_for(spec), 'dry run'), image, info,
                        plan_data, blocks, os.path.join(d, 's'), os.path.join(d, 'out.tsv'),
                        meta, a.watch_hwerr, a.allow_fault_reset, echo=echo,
                        say=lambda *x: None, **kw)
            try:
                s.run(first_only=a.first_block_only or first_case)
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
            res = s.run(a.resume, a.skip_hung, a.first_block_only or first_case)
        except Stop as e:
            print(str(e), file=sys.stderr)
            return e.code
        if first_case:
            first_case_report(s, spec)
        elif a.first_block_only:
            first_block_report(s, blocks, a.emu_records or os.path.join(
                BUILD, 'emu-master-p2-%s.tsv' % p))
        elif res:
            print('wrote', res)
        return 0
    finally:
        link.close()


def first_case_report(s, spec):
    """The first case's rows, printed, after a --first-case-only session."""
    recs = s.stored_records().get(0, [])
    c = spec['cases'][0]
    rows = case_rows_of([c], {0: recs})
    print('case %s: %d rows' % (c['name'], len(rows)))
    for a, n, step, res, val, cls in rows:
        print('  %-14s %08x %-14s %-9s %s' % (step, a, res, val, ','.join(cls)))
    print('stopped after case %s. Check the rows by hand; run with --resume to carry on.'
          % c['name'])


def first_block_report(s, blocks, emu_path):
    recs = s.stored_records().get(0, [])
    rows = block_rows(blocks, 0, recs)
    emu_path = emu_path or os.path.join(BUILD, 'emu-master-p2-read.tsv')
    lines, diff, have = side_by_side(rows, emu_path)
    path = os.path.join(s.sdir, 'block-0.txt')
    with open(path, 'w', newline='\n') as f:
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
    slave = getattr(a, 'core', 'master') == 'slave'
    way = 'srun' if getattr(a, 'slave_srun', False) else 'peek'
    cls = (PeekSession if way == 'peek' else SlaveSession) if slave else Session
    if slave:
        if p != 'read':
            sys.exit('--core slave: only the read pass runs on the slave')
        spec = slave_spec(getattr(a, 'records', None), way)
        info, image, blocks, plan_data = spec['info'], spec['image'], spec['blocks'], spec['plan']
        kw, sfx = dict(core='slave'), '-slave-' + way
    elif p == 'read':
        info, image, blocks, plan_data = built()
        spec, kw, sfx = None, {}, ''
    else:
        spec = pass_spec(p, records=getattr(a, 'records', None),
                         clear=getattr(a, 'clear_status', False),
                         only=[x for x in (getattr(a, 'cases', None) or '').split(',') if x]
                         or None)
        info, image, blocks, plan_data = spec['info'], spec['image'], spec['blocks'], spec['plan']
        kw, sfx = dict(pass_=p, rows=spec['rows'], flags=spec['flags']), '-' + p
    run_dir = a.run_dir or os.path.join(BUILD, 'emu-session-run' + sfx)
    sdir = a.session or os.path.join(BUILD, 'emu-session' + sfx)
    out = a.out or (os.path.join(BUILD, 'emu-slave-p2-session%s.tsv' % (
        '' if way == 'peek' else '-srun')) if slave else
                    os.path.join(BUILD, 'emu-master-p2-session%s.tsv' % sfx))
    if slave:
        meta = slave_meta(spec, a.bootloader, a.testos, side='emu', path=a.start)
    else:
        meta = emu_meta(info, a.bootloader, a.testos, a.start, spec)
    first_only = slave and a.first_block_only
    if p in CASE_TIERS:
        meta['cpu'] = 'interp' if a.interp else getattr(a, 'cpu', None) or 'translator'
        meta['run'] = ' '.join(k.replace(' ', '') for k in CASE_RUN_KEYS)
    runs = None
    for attempt in range(1, 5):
        guess_dir = os.path.join(BUILD, 'emu-session-guess')
        if os.path.exists(guess_dir):
            shutil.rmtree(guess_dir)
        g = cls(ChannelLink(fake_for(spec, runs=runs)), image,
                info, plan_data, blocks, guess_dir, os.path.join(guess_dir, 'out.tsv'), meta,
                a.watch_hwerr, say=lambda *x: None, **kw)
        try:
            g.run(first_only=first_only)
        except Stop:
            pass
        pre, start = emu_prepare(a.bootloader, a.testos, run_dir, a.start, a.start_ms)
        out_dir = emu_run(run_dir, g.sent, pre, start, a.interp,
                          '%s, session pass %d' % (a.start, attempt),
                          CASE_RUN_KEYS if p in CASE_TIERS else (), getattr(a, 'cpu', None))
        pairs = replies(os.path.join(out_dir, 'cdc.log'))
        if os.path.exists(sdir):
            shutil.rmtree(sdir)
        s = cls(ReplayLink(pairs, out_dir), image, info, plan_data, blocks, sdir, out, meta,
                a.watch_hwerr, a.allow_fault_reset, say=lambda *x: None, **kw)
        try:
            res = s.run(first_only=first_only)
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
            if first_only:
                rows = block_rows(blocks, 0, s.stored_records().get(0, []))
                for r in rows:
                    print('  %08x/%-2d %-8s %s' % (r[0], 8 * r[1], r[3], r[4]))
                return 0
            return 0 if res else 1
        runs = {}
        for req, rep in pairs:
            if req[0] == MON_BUS and slave:
                ss = bus_sessions(req[1:])
                if ss[0][0] == S_SRUN:
                    got = bus_replies(rep[1:], 1)[0] if rep and rep[0] == 0 else (False,) * 3
                    runs[ss[0][2] & 0xFFFF] = got[2] if got[0] and got[1] == S_SRUN else None
            if req[0] == MON_RUN:
                blk = struct.unpack('<I', req[5:9])[0] & 0xFFFF
                runs[blk] = struct.unpack('<I', rep[1:5])[0] if rep and len(rep) == 5 else None
    sys.exit('the driver and the emulator run did not agree after 4 passes')


# --- The slave's read pass ----------------------------------------------------------------
#
# Two ways to read the slave, both through the master's monitor with MON_BUS programs of bridge
# sessions only (no MON_RUN, so the master's run note is not written, and nothing is written to
# a register, the flash, the OTP or the drive on either core). NEITHER HAS RUN AGAINST A UNIT.
#
# peek (the default): each register PEEKed twice by the slave's own server, one session a
#   program. It needs only requests 0x0E, which the test OS on the unit (testos b11e9a21) has.
#   Nothing catches a read that raises an exception: the slave's fault handler idles until the
#   power switch. So the plan holds only what the master read `ok`, 32-bit registers only (a
#   PEEK is a 32-bit load), and a hang leaves out the one register it stopped on.
# srun: the read routine (sweep.S built for the slave, its never-read table from reads.tsv's
#   rows for the slave) POKEd into the slave's load region (the master's addresses), SRUN a block
#   at a time, its results PEEKed back; its own exception handler catches a faulting read. It
#   needs request 0x10, which came with waffle-boot 1f7387d: the test OS on the unit predates it
#   (its slave takes 0x10 for a request of another kind and the session's reply is garbage, as
#   emu-xy shows), so this way waits for a test OS built from 1f7387d or later.
#
# The plan: the registers of hrm_registers.tsv that read `ok` on the master (the committed
# fixture), at their own width, and the core MMR words that did, less SLAVE_LEAVE_OUT and
# whatever reads.tsv skips or labels for the slave; SLAVE_BLOCK registers a block at most, one
# instance a block, USB0 last.

SLAVE_BLOCK = 16
SLAVE_LAST = ['USB0']           # unused on the slave and may not be clocked there: last
SLAVE_LEAVE_OUT = [
    (0x20004000, 0x20004FFF, 'SEC0: the slave test OS sets it up (wb_sec_init); the routine '
                             'reads SEC0_FCTL and SEC0_SCTL7 itself before it runs'),
    (0x20040000, 0x200400FF, 'PORTA, PORTB: the bridge\'s lines (PA4 ready, PB2 attention, '
                             'PB15 the master\'s select) and the test OS\'s pins'),
    (0x20055000, 0x20058FFF, 'SPI0, SPI1, SPI2, SPIHP0: every SPI block; the slave\'s SPI2 is '
                             'the bridge'),
    (0x20076000, 0x20076FFF, 'MSI0: the eMMC host, which the slave test OS drives (its drive, '
                             'the run note\'s volume), and its FIFO'),
    (0x20080000, 0x20085FFF, 'DMA4 to DMA9: the SPIs\' channels; DMA8 and DMA9 serve the '
                             'bridge on the slave'),
    (0x40000000, 0x4FFFFFFF, 'the SPI2 memory window')]
SLAVE_RES_HDR = 8               # results header words read back after each SRUN


def slave_left_out(a, n):
    for s_, e, why in SLAVE_LEAVE_OUT:
        if a <= e and a + n - 1 >= s_:
            return why
    return None


def slave_probes(records=None, regs=None, reads_path=None, words_only=False):
    """The slave read pass's blocks, [(name, [(addr, bytes, class, row)])]; 32-bit registers
    only with `words_only` (the peek way)."""
    regs = regs if regs is not None else registers()
    _, rows = read_records(records or FIXTURE)
    ok = {(a, w // 8) for (a, w, _), (res, _, _) in rows.items() if res == 'ok'}
    cls = ranges(reads_path or os.path.join(HERE, 'reads.tsv'), 'slave')
    by = {}
    seen = set()
    for a, w, inst, _ in sorted(regs):
        n = w // 8
        if (a, n) not in ok or (a, n) in seen or slave_left_out(a, n) or \
                (words_only and (n != 4 or a & 3)):
            continue
        c, r = read_class(cls, a, n)
        if c in ('skip', 'labelled'):
            continue
        seen.add((a, n))
        by.setdefault(inst, []).append((a, n, c, r))
    core = sorted(a for a, n in ok if a < SYS_START and n == 4)
    for a in core:
        c, r = read_class(cls, a, 4)
        if c not in ('skip', 'labelled') and not slave_left_out(a, 4):
            by.setdefault('core %08x' % (a & ~0xFFF), []).append((a, 4, c, r))
    names = sorted(by, key=lambda k: (k in SLAVE_LAST, by[k][0][0] < SYS_START, by[k][0][0]))
    blocks = []
    for name in names:
        lst = by[name]
        parts = (len(lst) + SLAVE_BLOCK - 1) // SLAVE_BLOCK
        for k in range(parts):
            blocks.append(('%s%s' % (name, ' %d/%d' % (k + 1, parts) if parts > 1 else ''),
                           lst[k * SLAVE_BLOCK:(k + 1) * SLAVE_BLOCK]))
    return blocks


def slave_spec(records=None, way='peek'):
    """The slave read pass the `way` (peek or srun): its plan and blocks, and for srun its
    routine (build/sweep-slave.bin)."""
    blocks = slave_probes(records, words_only=way == 'peek')
    data = plan_bytes(blocks)
    h = hashlib.sha256(data).hexdigest()[:16]
    if way == 'peek':
        # no routine: the probe is the peek way itself, named by its plan
        info, image = dict(entry=0, sha='peek-' + h[:11]), b''
    else:
        info = build('slave')
        with open(os.path.join(BUILD, 'sweep-slave.bin'), 'rb') as f:
            image = f.read()
    with open(os.path.join(BUILD, 'plan-slave-%s.bin' % way), 'wb') as f:
        f.write(data)
    return dict(name='read', core='slave', way=way, info=info, image=image, blocks=blocks,
                plan=data, plan_hash=h, rows=rows_from, flags=0)


def slave_lines(spec):
    """What the slave pass reads, block by block, and what it leaves out."""
    n = sum(len(lst) for _, lst in spec['blocks'])
    if spec['way'] == 'peek':
        out = ['slave read pass, the peek way: plan %s: %d blocks, %d registers, each PEEKed '
               'twice (%d bridge sessions and the checks)' % (spec['plan_hash'],
                                                              len(spec['blocks']), n, 2 * n)]
    else:
        out = ['slave read pass, the srun way: routine sweep-slave.bin (sha256 %s), plan %s: %d '
               'blocks, %d registers, %d bytes to POKE'
               % (spec['info']['sha'], spec['plan_hash'], len(spec['blocks']), n,
                  len(spec['image']) + len(spec['plan']))]
    for i, (name, lst) in enumerate(spec['blocks']):
        out.append('  block %3d %-16s %s' % (i, name, ' '.join(
            '%08x/%d%s' % (a, 8 * k, '' if c is None else '(%s)' % c) for a, k, c, _ in lst)))
    out.append('left out on the slave:')
    for s_, e, why in SLAVE_LEAVE_OUT:
        out.append('  %08x-%08x %s' % (s_, e, why))
    out.append('  every register that did not read ok on the master, and what reads.tsv skips '
               'or labels for the slave')
    return out


SLAVE_STUCK = (
    'THE SLAVE DID NOT ANSWER %s.\nIt is most likely stuck on a bus read that never completes: '
    'it has no watchdog and stays stuck until the unit is switched off. The master still '
    'answers, but leave it alone: its RUN writes its note through the slave.\n'
    '  1. Send the unit nothing else (no RUN, no other pass).\n'
    '  2. Switch the unit off with the power switch and on again; its normal start comes back. '
    'This pass wrote no register, no flash, no OTP and nothing to the drive.\n'
    '  3. Start the test OS again as before (the ram-boot), then run the same command with '
    '--resume: %s')


class SlaveSession(Session):
    """The read pass on the slave over the master's monitor: PING and LAST (never cleared) of
    the master, then only MON_BUS programs of slave sessions: PEEK of the results area and of
    the slave's SEC0_FCTL and SEC0_SCTL7, POKE of the routine and the plan into their place,
    SRUN of the routine. The session log and records are the read pass's."""

    def guard(self, p):
        op = p[0]
        if op in (MON_PING, MON_LAST):
            return Session.guard(self, p)
        if op != MON_BUS:
            raise Stop('refused to send monitor request %d: the slave pass sends only PING, LAST '
                       'and slave sessions (BUS)' % op)
        try:
            sessions = bus_sessions(p[1:])
        except ValueError as e:
            raise Stop('refused a BUS program that is not slave sessions: %s' % e)
        for cmd, a0, a1, us in sessions:
            if cmd == S_PEEK:
                if us != RISE_US or not (a0 in (SEC_FCTL, SEC_SCTL7)
                                         or RES_ADDR <= a0 and a0 + 4 <= LOAD_END):
                    raise Stop('refused to PEEK %08x on the slave: only its SEC fault registers '
                               'and the results area' % a0)
            elif cmd == S_POKE:
                if us != RISE_US or not (BASE <= a0 and a0 + 4 <= RES_ADDR) or a0 & 3:
                    raise Stop('refused to POKE %08x on the slave: only the routine and the plan '
                               '(%08x to %08x)' % (a0, BASE, RES_ADDR))
            elif cmd == S_SRUN:
                if len(sessions) != 1 or a0 != self.info['entry'] or us != SRUN_US:
                    raise Stop('refused to SRUN %08x: only the routine at %08x, alone in its '
                               'program' % (a0, self.info['entry']))
                if a1 & ~(0xFFFF | ARG_EMPTY):
                    raise Stop('refused to SRUN with argument %08x: the slave pass sets only the '
                               'block and the empty bit (no watch: it writes SCTL7)' % a1)
            else:
                raise Stop('refused slave request %02x' % cmd)

    def retryable(self, payload):
        if payload[0] == MON_BUS:
            try:
                return all(c == S_PEEK for c, _, _, _ in bus_sessions(payload[1:]))
            except ValueError:
                return False
        return Session.retryable(self, payload)

    def sessions(self, what, sessions, timeout=REPLY_S):
        """A program of slave sessions through the monitor; [(answered, w0, w1)]."""
        r = self.checked(what, bytes([MON_BUS]) + bus_program(sessions), timeout)
        return bus_replies(r, len(sessions))

    def stuck(self, what, after):
        return Stop(SLAVE_STUCK % (what, after), code=2)

    def peek(self, addrs):
        """Words of the slave; a PEEK program whose sessions do not all answer is sent again
        (a read of RAM or of the two SEC words), then the session stops."""
        out = []
        for k in range(0, len(addrs), BUS_SESSIONS):
            part = addrs[k:k + BUS_SESSIONS]
            for attempt in range(1, ATTEMPTS + 1):
                got = self.sessions('peek', [(S_PEEK, a, 0, RISE_US) for a in part])
                if all(ok and w0 == S_PEEK for ok, w0, _ in got):
                    break
                self.repeats += 1
                self.log_retry('PEEK %08x x%d: a session did not answer (try %d of %d)'
                               % (part[0], len(part), attempt, ATTEMPTS))
            else:
                raise self.stuck('a PEEK of %08x' % part[0], 'the session goes on where it '
                                 'stopped (a PEEK changes nothing)')
            out += [w1 for _, _, w1 in got]
        return out

    def read(self, addr, k):
        return self.peek([addr + 4 * i for i in range(k)])

    def preflight(self):
        fctl, sctl = self.peek([SEC_FCTL, SEC_SCTL7])
        if fctl == 0xDEADBEEF or sctl == 0xDEADBEEF:
            raise Stop('the slave refused to PEEK its SEC registers: is the test OS with the '
                       'slave run (waffle-test-mon.ldr) running?')
        armed = fctl & FCTL_EN and fctl & FCTL_SREN and sctl & SCTL_FEN
        self.say('pre-flight (slave): SEC0_FCTL %08x, SEC0_SCTL7 %08x: a bus error %s reset the '
                 'slave' % (fctl, sctl, 'WOULD' if armed else 'would not'))
        if armed and not self.allow_fault_reset:
            raise Stop('stopped before loading anything: the slave\'s SEC would reset it on a bus '
                       'error. Nothing was run. --allow-fault-reset goes on past this check; the '
                       'routine still makes its own and refuses to run')
        return fctl, sctl

    def load(self):
        words = []
        for base, data in ((BASE, self.image), (PLAN_ADDR, self.plan_data)):
            data += bytes(-len(data) % 4)
            words += [(base + o, struct.unpack_from('<I', data, o)[0])
                      for o in range(0, len(data), 4)]
        for k in range(0, len(words), BUS_SESSIONS):
            part = words[k:k + BUS_SESSIONS]
            got = self.sessions('poke', [(S_POKE, a, v, RISE_US) for a, v in part])
            for (a, _), (ok, w0, w1) in zip(part, got):
                if not ok or w0 != S_POKE:
                    raise self.stuck('a POKE of %08x (loading the routine and the plan)' % a,
                                     'it loads them again and goes on')
                if w1 != 0:
                    raise Stop('the slave refused to POKE %08x (%08x): nothing was run' % (a, w1))

    def start(self):
        self.ping()
        note = self.note = Session.last(self)
        if note:
            self.say('the master\'s monitor holds a note: a routine never returned on the master, '
                     '%08x(%08x); the slave pass does not use RUN' % note)
        try:
            self.preflight()
        except Stop as e:
            # a block an earlier session left running hung the slave if it answers nothing now
            for b, v in sorted(self.states().items()):
                if v == 'running':
                    self.mark(b, 'hung' if e.code == 2 else 'failed',
                              'left running by an earlier session; the slave %s'
                              % ('did not answer' if e.code == 2 else 'answered'))
            raise
        for b, v in sorted(self.states().items()):
            if v == 'running':
                self.mark(b, 'failed', 'left running by an earlier session; the slave answers')
        self.load()

    def run_block(self, i):
        name, lst = self.blocks[i]
        span = block_span(lst)
        where = '%s, %08x to %08x' % (name, span[0], span[1]) if span else name
        probes_n = sum(1 for _, _, c, _ in lst if c not in ('skip', 'labelled'))
        first = self.count is None or self.count + probes_n + 1 > RES_MAX
        arg = i | (ARG_EMPTY if first else 0)
        self.log['next'] = i
        self.mark(i, 'running', 'RUN %08x(%08x)' % (self.info['entry'], arg))
        try:
            (ok, w0, ret), = self.sessions('srun %d' % i, [(S_SRUN, self.info['entry'], arg,
                                                             SRUN_US)],
                                           SRUN_US / 1e6 + RUN_SLACK_S + 2)
        except Stop:
            self.mark(i, 'failed', 'the monitor did not take the SRUN program')
            raise
        if not ok or w0 != S_SRUN:
            self.log['next'] = i + 1
            self.mark(i, 'hung', 'no answer to SRUN (reply %s %s)'
                      % ('-' if w0 is None else '%08x' % w0, '-' if ret is None else '%08x' % ret))
            raise self.stuck('BLOCK %d (%s)' % (i, where),
                             'block %d is marked hung in %s and left out; the session goes on '
                             'after it' % (i, self.log_path))
        if ret == 0xDEADBEEF:
            self.mark(i, 'failed', 'the slave refused SRUN')
            raise Stop('the slave refused SRUN of %08x: is its test OS the one with SRUN '
                       '(waffle-test-mon.ldr)?' % self.info['entry'])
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


LIVE_ADDR = RES_ADDR             # the word the peek way reads to see whether the slave answers
TESTOS_WITHOUT_SRUN = {'b11e9a21b2a5a599'}  # test OS images (sha256, 16) whose slave has no 0x10


class PeekSession(SlaveSession):
    """The peek way: each register of the plan PEEKed twice by the slave's own server, one
    session a program, after the master's PING and LAST (never cleared), a PEEK of a RAM word
    of the slave (LIVE_ADDR: does it answer) and of its SEC0_FCTL and SEC0_SCTL7. Nothing is
    loaded or run.

    A register whose PEEK gets no answer is followed by a PEEK of LIVE_ADDR. If that answers,
    the bridge lost a session: the register is read again (ATTEMPTS in all). If it does not,
    the slave is stuck on that register: the session log keeps it in `bad`, the block is marked
    failed, and the session stops with the power-switch steps; --resume runs the block again
    without it (its row `hang`). Before each register the log names it (`at`), so a session the
    host lost in the middle of a block leaves that register out too when it resumes."""

    def guard(self, p):
        op = p[0]
        if op in (MON_PING, MON_LAST):
            return Session.guard(self, p)
        if op != MON_BUS:
            raise Stop('refused to send monitor request %d: the peek way sends only PING, LAST '
                       'and PEEK sessions (BUS)' % op)
        try:
            sessions = bus_sessions(p[1:])
        except ValueError as e:
            raise Stop('refused a BUS program that is not slave sessions: %s' % e)
        for cmd, a0, _, us in sessions:
            if cmd != S_PEEK or us != RISE_US:
                raise Stop('refused slave request %02x: the peek way only PEEKs' % cmd)
            if a0 not in self.allowed:
                raise Stop('refused to PEEK %08x on the slave: not in the plan, not the SEC '
                           'fault registers and not %08x' % (a0, LIVE_ADDR))

    @property
    def allowed(self):
        if getattr(self, '_allowed', None) is None:
            self._allowed = {a for _, lst in self.blocks for a, n, c, _ in lst
                             if c not in ('skip', 'labelled')} | {SEC_FCTL, SEC_SCTL7, LIVE_ADDR}
        return self._allowed

    def retryable(self, payload):
        # a PEEK of a register of the plan (nothing read-sensitive is in it), of the SEC's two
        # words or of RAM changes nothing; the driver reads each register twice anyway
        return Session.retryable(self, payload) or payload[0] == MON_BUS

    def one(self, addr):
        """(answered, value) of one PEEK."""
        (ok, w0, w1), = self.sessions('peek', [(S_PEEK, addr, 0, RISE_US)])
        return ok and w0 == S_PEEK, w1

    def alive(self):
        return self.one(LIVE_ADDR)[0]

    def bad(self):
        return set(self.log.get('bad', []))

    def start(self):
        self.ping()
        note = self.note = Session.last(self)
        if note:
            self.say('the master\'s monitor holds a note: a routine never returned on the master, '
                     '%08x(%08x); the peek way does not use RUN' % note)
        for b, v in sorted(self.states().items()):
            if v == 'running':
                at = self.log.get('at')
                if at is not None and at not in self.bad():
                    self.log.setdefault('bad', []).append(at)
                self.mark(b, 'failed', 'left running by an earlier session%s' % (
                    '; %08x, the register it was on, is left out' % at if at is not None else ''))
        if not self.alive():
            raise self.stuck('a PEEK of %08x (RAM, before anything else)' % LIVE_ADDR,
                             'the session goes on where it stopped')
        self.preflight()

    def run_block(self, i):
        name, lst = self.blocks[i]
        bad = self.bad()
        probes = [(a, n) for a, n, c, _ in lst if c not in ('skip', 'labelled') and a not in bad]
        self.log['next'] = i
        self.mark(i, 'running', 'PEEK %d registers' % len(probes))
        recs = []
        for a, n in probes:
            self.log['at'] = a
            self.save_log()
            vals = []
            for _ in range(2):
                for attempt in range(1, ATTEMPTS + 1):
                    ok, v = self.one(a)
                    if ok:
                        break
                    if not self.alive():
                        self.log.setdefault('bad', []).append(a)
                        self.log['at'] = None
                        self.mark(i, 'failed', 'the slave stopped answering at %08x: left out '
                                  'from here on' % a)
                        raise self.stuck(
                            'BLOCK %d (%s) AT %08x' % (i, name, a),
                            '%08x is kept in %s as the one that stopped it; the block runs '
                            'again without it, its row `hang`' % (a, self.log_path))
                    self.repeats += 1
                    self.log_retry('PEEK %08x: no answer, the slave answers RAM (try %d of %d)'
                                   % (a, attempt, ATTEMPTS))
                else:
                    self.mark(i, 'failed', 'PEEK %08x: no answer in %d tries' % (a, ATTEMPTS))
                    raise Stop('the slave answers a PEEK of RAM but not of %08x (%d tries): the '
                               'session stops; --resume runs block %d again' % (a, ATTEMPTS, i))
                vals.append(v)
            recs.append((a, 1, 0, ST_OK, vals[0], vals[1]))
        recs.append((i, len(probes), 0, ST_BLOCK, 0, 0))
        self.log['at'] = None
        self.append_records(i, recs)
        self.log['next'] = i + 1
        self.mark(i, 'done', '%d records' % len(recs))
        return recs

    def run(self, resume=False, skip_hung=False, first_only=False):
        if skip_hung:
            raise Stop('--skip-hung is not for the peek way: --resume leaves out the register '
                       'that stopped the slave')
        return Session.run(self, resume, False, first_only)

    def finish(self):
        st = self.states()
        left = [i for i in range(len(self.blocks)) if st.get(i) != 'done']
        if left:
            self.say('%d blocks not done yet (first: %d): run again with --resume'
                     % (len(left), left[0]))
            return None
        bad = self.bad()
        stored = self.stored_records()
        recs = []
        for i in range(len(self.blocks)):
            recs += stored[i]
        blocks = [(name, [x for x in lst if x[0] not in bad]) for name, lst in self.blocks]
        rows = self.rows(blocks, recs)
        rows += [(a, n, 'r', 'hang', '-', ['reason=slave stopped'])
                 for _, lst in self.blocks for a, n, _, _ in lst if a in bad]
        rows.sort(key=lambda r: (r[0], r[1]))
        if self.link.audit_dir:
            add_emu_classes(rows, self.link.audit_dir, 'slave')
        write_records(self.out, self.meta, rows)
        self.say(summary(self.out, rows, 0, len(bad)))
        return self.out


def slave_meta(spec, bootloader=None, testos=None, label=None, side='unit', path='ram-boot'):
    meta = unit_meta(spec['info'], bootloader, testos, label)
    meta.update(side=side, core='slave', plan='slave-%s %s' % (spec['way'], spec['plan_hash']))
    if side == 'emu':
        meta['chain'] = meta['chain'].replace('first-stage=factory', 'first-stage=emu-xy') \
            .replace('start=ram-boot', 'start=%s' % path)
        meta['emu_xy'] = git_commit()
        if STRICT_KEYS:
            meta['strict'] = ' '.join(k.replace(' ', '') for k in STRICT_KEYS)
        meta['setting'] = current_setting()
    return meta


def slave_unit(a):
    """`sweep.py unit --core slave`: the read pass on the slave (the read pass only)."""
    if (getattr(a, 'pass_', None) or 'read') != 'read':
        sys.exit('--core slave: only the read pass runs on the slave')
    if a.watch_hwerr:
        sys.exit('--core slave: no --watch-hwerr (the routine would write the slave\'s SCTL7)')
    way = 'srun' if getattr(a, 'slave_srun', False) else 'peek'
    if way == 'srun' and (not a.testos or sha16(a.testos) in TESTOS_WITHOUT_SRUN):
        sys.exit('--slave-srun needs --testos, a test OS whose slave takes request 0x10 (built '
                 'from waffle-boot 1f7387d or later); %s. Nothing was opened'
                 % ('none was named' if not a.testos else
                    'this one (%s) predates it' % sha16(a.testos)))
    spec = slave_spec(getattr(a, 'records', None), way)
    cls = PeekSession if way == 'peek' else SlaveSession
    for line in slave_lines(spec):
        print(line)
    info, image, blocks, plan_data = spec['info'], spec['image'], spec['blocks'], spec['plan']
    sdir = a.session or os.path.join(BUILD, 'unit-session-slave-' + way)
    out = a.out or os.path.join(BUILD, 'unit-slave-p2-read.tsv')
    meta = slave_meta(spec, a.bootloader, a.testos, a.unit_label)
    if a.dry_run:
        import tempfile
        n = [0]

        def echo(what, payload):
            n[0] += 1
            print('%5d %-8s %-24s %s' % (n[0], what.split()[0], describe(payload),
                                         frame(payload, n[0]).hex()))
        with tempfile.TemporaryDirectory() as d:
            s = cls(ChannelLink(fake_for(spec), 'dry run'), image, info, plan_data,
                    blocks, os.path.join(d, 's'), os.path.join(d, 'out.tsv'), meta,
                    allow_fault_reset=a.allow_fault_reset, echo=echo,
                    say=lambda *x: None, core='slave')
            try:
                s.run(first_only=a.first_block_only)
            except Stop as e:
                print('dry run stopped: %s' % e)
        print('dry run: %d frames; no device was opened.%s' % (n[0], ' The PEEKs after each SRUN '
              'are sized by a stand-in monitor\'s records; on a unit they follow its answers.'
              if way == 'srun' else ''))
        return 0
    link = UnitLink(a.port or os.environ.get('TESTOS_PORT'))
    try:
        s = cls(link, image, info, plan_data, blocks, sdir, out, meta,
                allow_fault_reset=a.allow_fault_reset, core='slave')
        try:
            res = s.run(a.resume, a.skip_hung, a.first_block_only)
        except Stop as e:
            print(str(e), file=sys.stderr)
            return e.code
        if a.first_block_only:
            first_block_report(s, blocks, a.emu_records or os.path.join(
                BUILD, 'emu-slave-p2-session.tsv'))
        elif res:
            print('wrote', res)
        return 0
    finally:
        link.close()


# --- Command line -------------------------------------------------------------------------

# --- The boot stage's read pass (unit --stage bootloader) ---------------------------------
#
# waffle-boot's bootloader serves developer requests from held mode (the boot menu) on the
# monitor's frame id (waffle-boot: src/include/waffle/host/devhost.h): PING answers "DEV1" (the
# test OS's monitor answers "MON1"), READ (addr:4 words:1, 1 to 60 words) reads the master's
# registers and core MMRs, SREAD (addr:4) one word of the slave over the bridge. They answer only
# with Developer mode on and the host link's session "approved" (the hold) or "trusted": an
# "approved, no hold" session gets status 4, developer mode off status 1. A READ is a plain load
# with no exception handler behind it, so only words that read `ok` in the read pass under the
# test OS are asked (stages.tsv). The pass writes nothing: no WRITE, no RUN, no hand-over.

DEV_PING, DEV_READ, DEV_SREAD = 0, 1, 20
DEV_MAGIC = 0x44455631          # "DEV1"
DEV_STATUS = {0: 'ok', 1: 'refused (Developer mode off, or an address it refuses)',
              2: 'malformed', 4: 'not approved (the host link\'s session)'}
DEV_READ_MAX = 60
DEV_REFUSED_WORD = 0xDEADBEEF   # what READ gives for a word it refuses
STAGES = ['bootloader']
STAGE_FIXTURES = {'master': 'unit-master-p2-read.tsv', 'slave': 'unit-slave-p2-read.tsv'}
STAGE_NEVER = [(0x20055000, 0x20058FFF, 'SPI0, SPI1 and SPI2'), (0x20075000, 0x20075FFF, 'the OTP')]
STAGE_APPROVED = ('approved', 'trusted')
STAGE_TIMEOUT = 3.0             # a READ or SREAD's reply (a slave word waits on the bridge)


def stage_regs(path=None, fixtures=None):
    """{core: [(addr, name, why)]} of stages.tsv, every word of a range, in the file's order.
    Stops (sys.exit) on a word that did not read `ok` (32 bits) in that core's read-pass
    fixture, one outside the developer requests' reach (the MMRs 20000000 to 2fffffff and the
    core MMRs 1fc00000 to 1fffffff, aligned), one in STAGE_NEVER, or one listed twice."""
    path = path or os.path.join(HERE, 'stages.tsv')
    fixtures = fixtures or os.path.join(ROOT, 'crates', 'cli', 'tests', 'hw_sweep')
    ok = {}
    for core, name in STAGE_FIXTURES.items():
        _, rows = read_records(os.path.join(fixtures, name))
        ok[core] = {a for (a, w, _), (res, _, _) in rows.items() if res == 'ok' and w == 32}
    out = {'master': [], 'slave': []}
    seen = set()
    for r in read_tsv(path):
        core = r['core']
        if core not in out:
            sys.exit('stages.tsv: no core %r' % core)
        lo, hi, step = known_addrs(r['addr'])
        for a in range(lo, hi + 4, step):
            where = 'stages.tsv: %s %08x (%s)' % (core, a, r['name'])
            if (core, a) in seen:
                sys.exit('%s: listed twice' % where)
            seen.add((core, a))
            if a & 3 or not (0x1FC00000 <= a < 0x30000000):
                sys.exit('%s: not a word the developer requests read' % where)
            for s, e, what in STAGE_NEVER:
                if s <= a <= e:
                    sys.exit('%s: %s is never read' % (where, what))
            if a not in ok[core]:
                sys.exit('%s: it did not read ok in %s, and a read that faults at the '
                         'bootloader has no handler' % (where, STAGE_FIXTURES[core]))
            out[core].append((a, r['name'], r['why']))
    return out


def stage_requests(regs, core):
    """[(what, payload, [addrs])]: PING, then the core's words: on the master READs of runs of
    consecutive words (at most 60 a request), on the slave one SREAD a word."""
    reqs = [('ping', bytes([DEV_PING]), [])]
    addrs = [a for a, _, _ in regs[core]]
    if core == 'slave':
        return reqs + [('sread', bytes([DEV_SREAD]) + struct.pack('<I', a), [a]) for a in addrs]
    run = []
    for a in addrs + [None]:
        if run and (a is None or a != run[-1] + 4 or len(run) == DEV_READ_MAX):
            reqs.append(('read', bytes([DEV_READ]) + struct.pack('<IB', run[0], len(run)), run))
            run = []
        if a is not None:
            run.append(a)
    return reqs


def stage_spec(stage, core, path=None):
    if stage not in STAGES:
        sys.exit('no stage %s' % stage)
    regs = stage_regs(path)
    reqs = stage_requests(regs, core)
    h = hashlib.sha256(b''.join(p for _, p, _ in reqs)).hexdigest()[:16]
    return dict(stage=stage, core=core, regs=regs[core], reqs=reqs, plan_hash=h,
                name='stage-' + stage)


def stage_lines(spec):
    """What the stage pass sends, printed before anything is opened."""
    n = len(spec['regs'])
    out = ['stage %s, %s: %d words in %d requests after PING, plan %s' % (
        spec['stage'], spec['core'], n, len(spec['reqs']) - 1, spec['plan_hash']),
        'it sends only PING (answer DEV1), %s; it writes nothing (no WRITE, no RUN, no hand-over)'
        % ('READ of these words' if spec['core'] == 'master' else
           'SREAD of these words (the master reads each from the slave over the bridge)'),
        'before the first request it reads the host link\'s session (hostlink.py\'s SESSION): '
        'it goes on only when the session is "approved" or "trusted"']
    for a, name, why in spec['regs']:
        out.append('  %08x %-24s %s' % (a, name, why))
    return out


def stage_meta(spec, side='unit', label=None, bootloader=None):
    meta = dict(side=side, core=spec['core'], point='bootloader-held', pass_=spec['name'],
                probe='developer-requests v1', plan='%s %s' % (spec['name'], spec['plan_hash']),
                chain='first-stage=%s waffle-boot=%s' % (
                    'factory' if side == 'unit' else 'emu-xy',
                    sha16(bootloader) if bootloader else 'unknown'),
                unit=label, emu_xy=git_commit() if side == 'emu' else None)
    if side == 'emu':
        if STRICT_KEYS:
            meta['strict'] = ' '.join(k.replace(' ', '') for k in STRICT_KEYS)
        meta['setting'] = current_setting()
    return meta


def stage_rows(spec, values):
    """Record rows (addr, 4, 'r', result, value, classes) from {addr: (result, value)}; a word
    with no answer is `hang`."""
    rows = []
    for a, _, _ in spec['regs']:
        res, v = values.get(a, ('hang', None))
        cls = []
        if res == 'ok' and spec['core'] == 'slave' and v == 0xFFFFFFFF:
            cls.append('bridge-failed?')        # SREAD's answer when the bridge request failed
        if res == 'ok' and spec['core'] == 'master' and v == DEV_REFUSED_WORD:
            cls.append('refused?')              # READ's answer for a word it refuses
        rows.append((a, 4, 'r', res, '-' if v is None else '%08x' % v, cls))
    return rows


def stage_values(spec, pairs):
    """{addr: (result, value)} from (request payload, reply payload or None) pairs."""
    values = {}
    by = {p: addrs for _, p, addrs in spec['reqs']}
    for req, rep in pairs:
        addrs = by.get(req)
        if not addrs:
            continue
        if rep is None:
            continue
        if rep[0] != 0:
            for a in addrs:
                values[a] = ('refused', None)
            continue
        for k, a in enumerate(addrs):
            if len(rep) >= 5 + 4 * k:
                values[a] = ('ok', struct.unpack_from('<I', rep, 1 + 4 * k)[0])
    return values


class StageSession:
    """The boot stage's read pass over a link to the bootloader's held mode: the host link's
    session read (`hl_state`, a callable: the unit's uses hostlink.py's Client), PING (DEV1),
    then each request of the plan, one at a time. The session's directory holds session.json:
    each request's state (`sent` before it goes, then `done` with its values, or `hang`). A
    request still `sent` when a session starts again with --resume is one the unit did not
    answer before the host lost it: it is left out (its words `hang`), never sent again."""

    def __init__(self, link, spec, sdir, out, meta, say=print, hl_state=None):
        self.link, self.spec, self.sdir, self.out, self.meta = link, spec, sdir, out, meta
        self.say, self.hl_state = say, hl_state
        self.allowed = {p for _, p, _ in spec['reqs']}
        self.log_path = os.path.join(sdir, 'session.json')
        self.sent = []

    def guard(self, p):
        """Only the plan's own requests: PING, and READ or SREAD of its words."""
        if p not in self.allowed or p[0] not in (DEV_PING, DEV_READ, DEV_SREAD):
            raise Stop('refused to send %s: the stage pass sends only its plan\'s PING, READ '
                       'and SREAD' % p[:8].hex())
        if p[0] == DEV_READ and not 1 <= p[5] <= DEV_READ_MAX:
            raise Stop('refused to READ %d words' % p[5])

    def call(self, p):
        self.guard(p)
        self.sent.append(p)
        return self.link.call(p, STAGE_TIMEOUT)

    def save(self, log):
        with open(self.log_path, 'w', newline='\n') as f:
            json.dump(log, f, indent=1)

    def run(self, resume=False):
        os.makedirs(self.sdir, exist_ok=True)
        log = None
        if os.path.exists(self.log_path):
            with open(self.log_path) as f:
                log = json.load(f)
            if not resume:
                raise Stop('%s holds a session: --resume to carry it on, or another --session'
                           % self.sdir, 2)
            if log.get('plan') != self.spec['plan_hash']:
                raise Stop('the session in %s is of another plan' % self.sdir, 2)
        log = log or {'plan': self.spec['plan_hash'], 'state': {}, 'values': {}, 'events': []}
        if self.hl_state is not None:
            st = self.hl_state()
            log['events'].append(['session', st])
            if st not in STAGE_APPROVED:
                self.save(log)
                raise Stop('the host link\'s session is "%s": the developer requests answer only '
                           '"approved" (hostlink.py approve, then hold 1 on the unit with "4 Host '
                           'link without hold" off) or "trusted" (hostlink.py auth). Nothing was '
                           'read' % st, 2)
        rep = self.call(self.spec['reqs'][0][1])
        if rep[:1] != b'\0' or len(rep) < 5:
            raise Stop('PING answered status %d (%s): is Developer mode on?'
                       % (rep[0], DEV_STATUS.get(rep[0], '?')), 2)
        magic = struct.unpack_from('<I', rep, 1)[0]
        if magic != DEV_MAGIC:
            raise Stop('PING answered %08x, not the bootloader\'s DEV1%s: nothing was read'
                       % (magic, ' (that is the test OS\'s monitor)' if magic == MON_MAGIC
                          else ''), 2)
        for i, (what, p, addrs) in enumerate(self.spec['reqs'][1:], 1):
            k = str(i)
            st = log['state'].get(k)
            if st == 'done' or st == 'hang':
                continue
            if st == 'sent':
                log['state'][k] = 'hang'
                log['events'].append([i, 'hang', 'left out: sent before the host lost it'])
                self.say('request %d (%s %08x) was sent and never answered: left out'
                         % (i, what, addrs[0]))
                self.save(log)
                continue
            log['state'][k] = 'sent'
            self.save(log)
            try:
                rep = self.call(p)
            except (NoReply, BadFrame) as e:
                log['state'][k] = 'hang'
                log['events'].append([i, 'hang', str(e)])
                self.save(log)
                raise Stop('THE UNIT DID NOT ANSWER %s %08x (%s). Send it nothing else: power '
                           'switch off and on, the boot menu as before, then the same command '
                           'with --resume (this request is left out)' % (what, addrs[0], e), 3)
            if rep[:1] == bytes([4]):
                log['state'][k] = None
                self.save(log)
                raise Stop('the unit answered "not approved": the session ended. Approve again '
                           'and --resume', 2)
            if rep[:1] == bytes([2]):
                raise Stop('the unit answered "malformed" to %s' % p.hex(), 2)
            vals = stage_values(self.spec, [(p, rep)])
            log['values'].update({'%08x' % a: [r, v] for a, (r, v) in vals.items()})
            log['state'][k] = 'done'
            self.save(log)
        values = {int(a, 16): (r, v) for a, (r, v) in log['values'].items()}
        rows = stage_rows(self.spec, values)
        write_records(self.out, self.meta, rows)
        self.say(summary(self.out, rows, 0, 0))
        return self.out


class FakeBootloader:
    """A stand-in for the bootloader's held mode on a byte channel (ChannelLink): the
    developer requests as devhost.c answers them, the master's and the slave's words from
    `regs` and `sregs` (a word not there reads 0), `dev_mode`, `approved`, and `hang`: a word
    whose read never answers (the unit stops)."""

    def __init__(self, regs=None, sregs=None, dev_mode=True, approved=True, hang=()):
        self.regs, self.sregs = dict(regs or {}), dict(sregs or {})
        self.dev_mode, self.approved, self.hang = dev_mode, approved, set(hang)
        self.rx, self.out, self.dead, self.reqs = bytearray(), bytearray(), False, []

    def write(self, data):
        self.rx += data
        while b'\0' in self.rx:
            wire, _, rest = bytes(self.rx).partition(b'\0')
            self.rx = bytearray(rest)
            got = unframe(wire)
            if got is None or got[1] != MON_ID:
                continue
            self.reqs.append(got[2])
            rep = None if self.dead else self.answer(got[2])
            if rep is not None:
                self.out += frame(rep, got[0], route=REPLY_ROUTE)

    def read(self):
        data = bytes(self.out)
        self.out.clear()
        return data

    @staticmethod
    def mem_ok(a):
        return not a & 3 and (0x20000000 <= a < 0x30000000 or 0x1FC00000 <= a < 0x20000000) \
            and not 0x20075000 <= a < 0x20076000

    def answer(self, p):
        if not self.dev_mode:
            return bytes([1])
        if p[0] != DEV_PING and not self.approved:
            return bytes([4])
        if p[0] == DEV_PING:
            return b'\0' + struct.pack('<I', DEV_MAGIC)
        if p[0] == DEV_READ:
            a, k = struct.unpack_from('<IB', p, 1)
            if not 1 <= k <= DEV_READ_MAX:
                return bytes([2])
            if any(a + 4 * i in self.hang for i in range(k)):
                self.dead = True
                return None
            return b'\0' + b''.join(struct.pack('<I', self.regs.get(a + 4 * i, 0)
                                                if self.mem_ok(a + 4 * i) else DEV_REFUSED_WORD)
                                    for i in range(k))
        if p[0] == DEV_SREAD:
            a = struct.unpack_from('<I', p, 1)[0]
            if a in self.hang:
                return b'\0' + struct.pack('<I', 0xFFFFFFFF)    # the bridge call failed
            return b'\0' + struct.pack('<I', self.sregs.get(a, 0))
        return bytes([2])


def hostlink_mod():
    """waffle-boot's tools/hostlink.py as a module (WAFFLE_BOOT_DIR), as testos_mon() finds
    testos_mon.py. It is used only for its SESSION call; the tool never gives it a key."""
    d = os.environ.get('WAFFLE_BOOT_DIR')
    if not d:
        sys.exit('set WAFFLE_BOOT_DIR (a waffle-boot checkout): the stage pass reads the host '
                 'link\'s session with its tools/hostlink.py')
    path = os.path.join(d, 'tools', 'hostlink.py')
    if not os.path.isfile(path):
        sys.exit('no hostlink.py at %s' % path)
    import importlib.util
    sys.dont_write_bytecode = True
    sys.path.insert(0, os.path.dirname(path))
    spec = importlib.util.spec_from_file_location('hostlink', path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def unit_session_state(link):
    """The host link's session on the unit, by hostlink.py's Client over the monitor's open
    port (testos_mon.py's FdPort): one SESSION call, which changes nothing on the unit."""
    hl = hostlink_mod()
    client = hl.Client(link.tm.FdPort(link.mon))
    try:
        state = client.session()
    except hl.HostLinkError as e:
        raise Stop('host link: %s' % e, 2)
    link.drain()
    return state


def stage_unit(a):
    """`sweep.py unit --stage bootloader [--core slave]`: the stage pass on a unit in held mode,
    or --dry-run."""
    spec = stage_spec(a.stage, a.core)
    for line in stage_lines(spec):
        print(line)
    sfx = '' if a.core == 'master' else '-slave'
    sdir = a.session or os.path.join(BUILD, 'unit-session-stage-%s%s' % (a.stage, sfx))
    out = a.out or os.path.join(BUILD, 'unit-%s-stage-%s.tsv' % (a.core, a.stage))
    if a.dry_run:
        for i, (what, p, addrs) in enumerate(spec['reqs']):
            print('%5d %-6s %s' % (i, what, frame(p, i + 1).hex()))
        print('dry run: the host link\'s SESSION and %d frames; no device was opened'
              % len(spec['reqs']))
        return 0
    link = UnitLink(a.port)
    try:
        s = StageSession(link, spec, sdir, out, stage_meta(spec, 'unit', a.unit_label,
                                                           a.bootloader),
                         hl_state=lambda: unit_session_state(link))
        s.run(resume=a.resume)
    except Stop as e:
        print(str(e), file=sys.stderr)
        return e.code
    finally:
        link.close()
    return 0


# The emulator's way to the same place: the boot menu as for the ram-boot (a key held at power-on;
# 2 Settings, 1 Developer mode on, 8 back), but no "Host link without hold"; HELLO, then APPROVE
# (pending), then the number key 1 held 6 s (S15_HOLD_MS is 5 s) so the session is "approved";
# then the developer requests.
STAGE_MENU_DIGITS = [(8000, 2), (8500, 1), (9000, 8)]
STAGE_HOLD_NS = (12_500_000_000, 18_500_000_000)
STAGE_REQ_NS = 19_500_000_000
STAGE_GAP_NS = {'ping': 50_000_000, 'read': 5_000_000, 'sread': 20_000_000}


def stage_script(spec):
    lines = ['# hw-sweep: the boot stage read pass (tools/hw-sweep/sweep.py emu --stage)',
             '0ms keystatus %s' % HOLD_AT_POWER_ON]
    for ms, d in STAGE_MENU_DIGITS:
        k = digit_key(d)
        lines += ['%dms key %#x down' % (ms, k), '%dms key %#x up' % (ms + 100, k)]
    t = HOSTLINK_START_NS
    for seq, payload in ((1, bytes([0x00, 1, 3])), (2, bytes([0x02, 2]))):     # HELLO, APPROVE
        lines.append('%dns usb cdc send %s' % (t, frame(payload, seq, ident=HOSTLINK_ID).hex()))
        t += 50_000_000
    k = digit_key(1)
    lines += ['%dns key %#x down' % (STAGE_HOLD_NS[0], k),
              '%dns key %#x up' % (STAGE_HOLD_NS[1], k)]
    t = STAGE_REQ_NS
    for seq, (what, p, _) in enumerate(spec['reqs'], 1):
        lines.append('%dns usb cdc send %s' % (t, frame(p, seq).hex()))
        t += STAGE_GAP_NS[what]
    return '\n'.join(lines) + '\n', t


def stage_emu(a):
    """`sweep.py emu --stage bootloader [--core slave]`: the same requests in emu-xy, open loop;
    the record file and what the host link answered."""
    if not a.bootloader or not a.testos:
        sys.exit('emu needs --bootloader and --testos')
    spec = stage_spec(a.stage, a.core)
    run_dir = a.run_dir or os.path.join(BUILD, 'emu-run-stage-%s-%s' % (a.stage, a.core))
    emu_prepare(a.bootloader, a.testos, run_dir, 'os')
    text, end = stage_script(spec)
    with open(os.path.join(run_dir, 'script.txt'), 'w', newline='\n') as f:
        f.write(text)
    with open(os.path.join(run_dir, 'board.toml'), 'w', newline='\n') as f:
        f.write(board_file('bootloader.ldr', 'testos.ldr', end + 200_000_000, a.interp, (),
                           a.cpu))
    out_dir = os.path.join(run_dir, 'out')
    print('emu-xy: the boot menu, the host link\'s approval by the hold, %d requests from '
          '%.3f s to %.3f s guest time' % (len(spec['reqs']), STAGE_REQ_NS / 1e9, end / 1e9),
          flush=True)
    r = subprocess.run(emu_cmd() + ['run', os.path.join(run_dir, 'board.toml'), '--scenario',
                                    os.path.join(run_dir, 'script.txt'), '--out', out_dir],
                       capture_output=True, text=True)
    if r.returncode != 0:
        sys.stdout.write(r.stdout[-3000:] + r.stderr[-3000:])
        sys.exit('emu-xy failed')
    frames = cdc_frames(os.path.join(out_dir, 'cdc.log'))
    for _, way, _, ident, p in frames:
        if ident == HOSTLINK_ID and way == 'rx' and len(p) >= 3 and p[0] in (0x00, 0x02):
            s = p[3] if p[0] == 0x02 and len(p) > 3 else None
            print('host link %s: status %d%s' % (HL_CALLS[p[0]], p[2], '' if s is None else
                                                 ', session "%s"' % (HL_SESSIONS[s] if s < len(
                                                     HL_SESSIONS) else s)))
    pairs = replies(os.path.join(out_dir, 'cdc.log'))
    if pairs and pairs[0][1] is not None:
        rep = pairs[0][1]
        print('PING: status %d%s' % (rep[0], ', %08x' % struct.unpack_from('<I', rep, 1)[0]
                                     if len(rep) >= 5 else ''))
    bad = [rep[0] for _, rep in pairs[1:] if rep is not None and rep[0] != 0]
    if bad:
        print('%d requests answered status %d (%s)' % (len(bad), bad[0],
                                                       DEV_STATUS.get(bad[0], '?')))
    rows = stage_rows(spec, stage_values(spec, pairs))
    add_emu_classes(rows, out_dir, a.core)
    out = a.out or os.path.join(BUILD, 'emu-%s-stage-%s.tsv' % (a.core, a.stage))
    write_records(out, stage_meta(spec, 'emu', bootloader=a.bootloader), rows)
    print(summary(out, rows, sum(1 for _, rep in pairs if rep is None), 0))
    return out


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
                    help='unit --pass mask: the owner has said go for this tier (1 or 2) in '
                         'this session; without it the mask pass opens nothing. unit --pass '
                         'case-timer: go for tier case-timer arms the cases that write; '
                         'without it only the read-only cases run')
    ap.add_argument('--tier', choices=sorted(set(MASK_PASSES.values())),
                    help='--pass mask: the tier of writes.tsv (default 1, or the tier the owner\'s '
                         'go names); tier 2 is its own plan, session and record file (mask-2)')
    ap.add_argument('--repeat', type=int, default=1,
                    help='emu: run the pass this many times in one boot and record the last run '
                         '(a unit\'s second run of a pass without a restart between)')
    ap.add_argument('--slave-srun', action='store_true',
                    help='--core slave: the srun way (the read routine on the slave), for a test '
                         'OS whose slave takes request 0x10; default the peek way')
    ap.add_argument('--cases', help='--pass case-*: only these cases (comma-separated names)')
    ap.add_argument('--stage', choices=STAGES,
                    help='unit, emu, plan: the boot stage read pass at this stage (stages.tsv): '
                         'the bootloader\'s held mode, through its developer requests; --core '
                         'slave reads the slave\'s words over the bridge')
    ap.add_argument('--first-case-only', action='store_true',
                    help='unit --pass case-*: the first case only, its rows printed')
    ap.add_argument('--timed', dest='cpu', action='store_const', const='timed',
                    help='emu, emu-session --pass case-*: the timed tier (for `time` rules)')
    ap.add_argument('--gp-timer-hardware', action='store_true',
                    help='emu, emu-session: the GP timers\' hardware-true rules (the board\'s '
                         '`[strict] gp_timer_hardware = true`, docs/board.md): the default, so '
                         'this matters only with --reference-compatible')
    ap.add_argument('--dma-stat-hardware', action='store_true',
                    help='emu, emu-session: DMA STAT as a unit reads it (the board\'s `[strict] '
                         'dma_stat_hardware = true`, docs/board.md): the default, so this matters '
                         'only with --reference-compatible')
    ap.add_argument('--hardware-true', action='store_true',
                    help='emu, emu-session: every hardware-true rule (emu-xy\'s default; '
                         'accepted, does nothing)')
    ap.add_argument('--reference-compatible', action='store_true',
                    help='emu, emu-session: the reference boot emulator\'s readings where it and '
                         'a unit differ (the board\'s `[strict] hardware_true = false`, '
                         'docs/board.md); compare then checks the known list\'s entries for that '
                         'setting')
    a = ap.parse_args()
    a.pass_ = mask_pass_of(a.pass_, a.tier, a.owners_go)
    if a.repeat < 1 or (a.repeat > 1 and a.cmd != 'emu'):
        sys.exit('--repeat is a count from 1, for emu')
    if a.clear_status and a.pass_ != 'fault-status':
        sys.exit('--clear-status is for --pass fault-status')
    if a.watch_hwerr and a.pass_ not in ('read', 'dense'):
        sys.exit('--watch-hwerr is for the read routine (--pass read or dense)')
    if a.no_presets:
        OS_KEYS.append('reset_values = false')
    if a.hardware_true and a.reference_compatible:
        sys.exit('--hardware-true (the default) and --reference-compatible are two settings')
    if a.reference_compatible:
        STRICT_KEYS.append('hardware_true = false')
    if a.gp_timer_hardware:
        STRICT_KEYS.append('gp_timer_hardware = true')
    if a.dma_stat_hardware:
        STRICT_KEYS.append('dma_stat_hardware = true')
    if a.cases and a.pass_ not in CASE_TIERS:
        sys.exit('--cases is for the case passes')
    only = [x for x in (a.cases or '').split(',') if x] or None
    if a.stage and (a.pass_ != 'read' or a.cmd not in ('plan', 'unit', 'emu')):
        sys.exit('--stage is for plan, unit and emu, without --pass')
    if a.stage and a.cmd == 'plan':
        for line in stage_lines(stage_spec(a.stage, a.core)):
            print(line)
    elif a.stage and a.cmd == 'unit':
        sys.exit(stage_unit(a))
    elif a.stage and a.cmd == 'emu':
        stage_emu(a)
    elif a.cmd in ('plan', 'build') and a.pass_ in CASE_TIERS:
        for line in case_lines(pass_spec(a.pass_, a.core, only=only)):
            print(line)
    elif a.cmd in ('plan', 'build') and a.pass_ != 'read':
        for line in pass_lines(pass_spec(a.pass_, a.core, a.records, a.clear_status)):
            print(line)
    elif a.cmd == 'plan' and a.core == 'slave':
        for line in slave_lines(slave_spec(a.records, 'srun' if a.slave_srun else 'peek')):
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
        elif a.pass_ in MASK_PASSES:
            sys.exit('selftest: tier 1\'s (selftest --pass mask) checks the routine; a tier is the '
                     'same code with another list, run in emu-xy by `emu --pass mask --tier N`')
        elif a.pass_ in CASE_TIERS:
            ok = selftest_cases(a.pass_)
        else:
            selftest()
        print('selftest: %s' % ('passed' if ok else 'FAILED'))
        sys.exit(0 if ok else 1)
    elif a.cmd == 'emu':
        if not a.bootloader or not a.testos:
            sys.exit('emu needs --bootloader and --testos')
        spec = None if a.pass_ == 'read' else pass_spec(a.pass_, a.core, a.records,
                                                         a.clear_status, only)
        emu(a.bootloader, a.testos, a.out, a.watch_hwerr, a.start_ms, a.interp, a.run_dir,
            a.start, spec, a.cpu, a.repeat)
    elif a.cmd == 'unit':
        if a.resume and a.skip_hung:
            sys.exit('--resume or --skip-hung, not both')
        sys.exit(slave_unit(a) if a.core == 'slave' else unit(a))
    elif a.cmd == 'emu-session':
        if not a.bootloader or not a.testos:
            sys.exit('emu-session needs --bootloader and --testos')
        sys.exit(emu_session(a))
    elif a.cmd == 'decode':
        decode(a.files[0], a.out or os.path.join(BUILD, 'emu-master-p2-read.tsv'))
    elif a.cmd == 'compare':
        if file_header(a.files[0]).get('pass', '') in CASE_TIERS:
            text, ok = case_report(a.files[0], a.files[1], a.known)
        else:
            text, ok = report(a.files[0], a.files[1], a.known)
        if a.out:
            with open(a.out, 'w', newline='\n') as f:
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
