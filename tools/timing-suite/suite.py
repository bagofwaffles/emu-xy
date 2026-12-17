#!/usr/bin/env python3
"""The timing suite's driver (README.md beside it).

    suite.py build                       generate the kernels, assemble and link build/suite.bin
    suite.py emu  [--mode M] [--unit F]  run it in emu-xy (cost call); --unit replays the
                                         configuration a unit run recorded (CPLBs, caches)
    suite.py unit [--mode M] [--one]     run it on a unit through the test OS's monitor
    suite.py compare EMU UNIT            the table: rule, PRM, emu-xy, unit per benchmark
    suite.py all  [--unit F]             build, emu for each mode, compare when F is given

Results files are text, one `name kfirst kmin cfirst cmin` line per benchmark after a header
of `key value` lines. Modes: 3 the unit's configuration (BPEN and MPWEN), 2 BPEN clear (static
prediction), 7 BPEN with the predictor cleared before each repetition, 1 BPEN with posted MMR
writes off (MPWEN clear).
"""
import argparse
import json
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import benches as bx  # noqa: E402

BUILD = os.path.join(HERE, 'build')
BASE = 0x89F00000            # the test OS monitor's load address (top of its heap)
VERSION = 1
MODES = {3: 'bp-on', 2: 'bp-off', 7: 'bp-cold', 1: 'mpwen-off'}
PRESET_MAX = 80

RESULT_OFFS = dict(R_MAGIC=0, R_VERSION=4, R_COUNT=8, R_ARG=12, R_SYSCFG=16, R_BPCFG=20,
                   R_IMASK=24, R_DCTL=28, R_ICTL=32, R_IPEND=36, R_ICPLB_DFLT=40,
                   R_DCPLB_DFLT=44, R_SYSCFG_RUN=48, R_BPCFG_RUN=52, R_ICTL_RUN=56,
                   R_DCTL_RUN=60, R_DONE=64, R_CPLB=128, R_BENCH=384)
HS = ['ARG', 'IMASK', 'SYSCFG', 'BPCFG', 'DCTL', 'SP', 'FP', 'ENTRY', 'I', 'REP', 'KMIN', 'CMIN',
      'KFIRST', 'CFIRST', 'TPERIOD', 'BPRUN', 'DONE', 'DCTL_RUN', 'SAVED', 'DFLT']
ENTRY = ['LMA', 'END', 'VMA', 'K', 'C', 'ITERS', 'REPS', 'FLAGS', 'FADDR', 'FLEN', 'IADDR', 'ILEN']
REGIONS = [(bx.DATA_A, 0x1000), (bx.DATA_B, 0x1000), (bx.SCRATCH, 0x2000), (bx.L2DATA, 0x2000)]
HEADER_KEYS = ['R_SYSCFG', 'R_BPCFG', 'R_IMASK', 'R_DCTL', 'R_ICTL', 'R_IPEND', 'R_ICPLB_DFLT',
               'R_DCPLB_DFLT', 'R_SYSCFG_RUN', 'R_BPCFG_RUN', 'R_ICTL_RUN', 'R_DCTL_RUN', 'R_DONE']


def toolchain():
    d = os.environ.get('BFIN_GNU_BIN')
    if not d or not os.path.exists(os.path.join(d, 'bfin-elf-as')):
        sys.exit('no Blackfin toolchain: set BFIN_GNU_BIN to the directory of bfin-elf-as')
    return d


def constants():
    n = len(bx.BENCHES)
    c = dict(RESULT_OFFS)
    c.update(('HS_%s' % k, 4 * i) for i, k in enumerate(HS))
    c['HS_SIZE'] = 4 * len(HS)
    c.update(('E_%s' % k, 4 * i) for i, k in enumerate(ENTRY))
    c['ENTRY_SIZE'] = 4 * len(ENTRY)
    consts = dict(RESULTS_MAGIC=0x31525354, SUITE_VERSION=VERSION, RESULTS_BYTES=384 + 16 * n,
                  SAVE_BYTES=sum(b for _, b in REGIONS), PRESET_MAX=PRESET_MAX,
                  SYSCFG_KEEP=0xFFFFFFFF & ~0x300, BP_CFG_ADDR=0x1FC0A000, BP_CFG_OS=0x02778001,
                  DCTL_ADDR=0x1FC00004, ICTL_ADDR=0x1FC01004, IPEND_ADDR=0x1FC02108,
                  ICPLB_DFLT_ADDR=0x1FC01010, DCPLB_DFLT_ADDR=0x1FC00010,
                  ICPLB_ADDR0=0x1FC01100, ICPLB_DATA0=0x1FC01200, DCPLB_ADDR0=0x1FC00100,
                  DCPLB_DATA0=0x1FC00200, TPERIOD_ADDR=bx.TPERIOD,
                  KSTACK_TOP=bx.SCRATCH + 0x1F00 - 16)  # below the reboot record and the ROM's stack (0x11B01F00 up)
    c.update(consts)
    return c


def preprocess(text):
    """What this assembler lacks: named constants as offsets, and macros with register
    arguments. Constants become numbers; `LDA reg, sym` and `LDI reg, value` become the
    two half-register loads; `REGIONS` the region table; `.include "benches.inc"` the kernels."""
    c = constants()
    text = re.sub(r'^\t\.include "layout\.inc"\n', '', text, flags=re.M)
    text = re.sub(r'^\t\.macro L(DA|DI).*?\.endm\n', '', text, flags=re.M | re.S)
    text = text.replace('\tREGIONS\n', ''.join('\t.long %#x, %d\n' % (a, b // 4)
                                               for a, b in REGIONS))
    names = sorted(c, key=len, reverse=True)
    pat = re.compile(r'\b(' + '|'.join(names) + r')\b')
    text = pat.sub(lambda m: str(c[m.group(1)]), text)

    def ld(m):
        ind, reg, val = m.group(1), m.group(3), m.group(4).strip()
        try:
            v = eval(val, {}) & 0xFFFFFFFF
        except Exception:
            # A symbol: this assembler picks the half's relocation from .L and .H.
            return '%s%s.L = %s; %s.H = %s;' % (ind, reg, val, reg, val)
        return '%s%s.L = %#x; %s.H = %#x;' % (ind, reg, v & 0xFFFF, reg, v >> 16)
    return re.sub(r'^(\s*(?:\w+:\s*)?)LD(A|I) (\w+), (.*)$', ld, text, flags=re.M)


def kernel(label, setup, body, k, rts_label, pre='', teardown='', extra=''):
    return '\n'.join([
        '\t.align 32',
        f'{label}:',
        '\t[--SP] = RETS;',
        '\t' + pre,
        bx.COMMON,
        '\t' + setup,
        '\tR7 = CYCLES;',
        '\tB3 = R7;',
        '\tLSETUP (8f, 9f) LC1 = P4;',
        '8:',
        '\n'.join('\t' + body for _ in range(k)),
        '9:\tNOP;',
        '\tR1 = CYCLES;',
        '\tR0 = B3;',
        '\tR0 = R1 - R0;',
        '\tB2 = R0;',
        '\t' + teardown,
        '\tR0 = B2;',
        '\tRETS = [SP++];',
        '\tRTS;',
        f'{rts_label}:\tRTS;',
        extra,
        ''])


def gen():
    out, table, ld = [], [], []
    for i, b in enumerate(bx.BENCHES):
        # 'l1': in place in DDR, run from the instruction cache once warm (a unit's DDR is
        # cacheable; a hit costs what L1 SRAM costs, PRM p. 7-38); 'l2': copied to L2 first.
        sec = {'l1': f'.text.ddr{i}', 'l2': f'.ov{i}', 'ddr': f'.text.ddr{i}'}[b['place']]
        out.append(f'\t.section {sec}, "ax"')
        out.append(f'_b{i}_start:')
        for part, text in (('k', b['body']), ('c', b['ctrl'])):
            n = f'{i}{part}'
            sub = lambda t: t.replace('{n}', n)  # noqa: E731
            out.append(kernel(f'_b{i}_{part}', sub(b['setup']), sub(text), b['k'], f'_ret_{n}',
                              sub(b['kpre']) if part == 'k' else '', sub(b['teardown']),
                              sub(b['extra'])))
        out.append(f'_b{i}_stop:')
        if b['place'] in ('ddr', 'l1'):
            lma = end = vma = '0'
        else:
            vma = '%#x' % bx.L2CODE
            lma, end = f'_lma_ov{i}', f'_end_ov{i}'
            ld.append(f'\t.ov{i} {vma} : AT (_next_lma_{i}) {{ *(.ov{i}) }}')
        fa, fl = (b['flush'] or ('0', 0))
        table.append('\t.long %s, %s, %s, _b%d_k, _b%d_c, %d, %d, %d, %s, %d, _b%d_start, '
                     '(_b%d_stop - _b%d_start + 31) / 32'
                     % (lma, end, vma, i, i, b['iters'], b['reps'], b['flags'], fa, fl, i, i, i))
    out += ['\t.section .data', '\t.align 4', '\t.global _bench_count', '_bench_count:',
            '\t.long %d' % len(bx.BENCHES), '_bench_table:'] + table
    out += ['\t.section .bss', '\t.align 4096', '\t.global _ddr_buf', '_ddr_buf:', '\t.space 0x10000',
            '_ddr_buf2:', '\t.space 0x4000', '_ddr_buf3:', '\t.space 0x4000']
    return '\n'.join(out) + '\n', ld


def linker_script(ovs):
    lines = ['OUTPUT_FORMAT("elf32-bfin")', 'OUTPUT_ARCH(bfin)', 'ENTRY(_suite_entry)',
             'SECTIONS', '{', '\t. = %#x;' % BASE,
             '\t.text : { *(.text.entry) *(.text) *(.text.ddr*) }',
             '\t.data : { *(.data) }', '\t_next_lma_0 = LOADADDR(.data) + SIZEOF(.data);']
    idx = [int(re.match(r'\t\.ov(\d+)', o).group(1)) for o in ovs]
    prev = None
    for o, i in zip(ovs, idx):
        if prev is not None:
            lines.append(f'\t_next_lma_{i} = ALIGN(LOADADDR(.ov{prev}) + SIZEOF(.ov{prev}), 4);')
        elif i != 0:
            lines.append(f'\t_next_lma_{i} = _next_lma_0;')
        lines.append(o)
        lines.append(f'\t_lma_ov{i} = LOADADDR(.ov{i}); _end_ov{i} = LOADADDR(.ov{i}) + SIZEOF(.ov{i});')
        prev = i
    last = f'LOADADDR(.ov{prev}) + SIZEOF(.ov{prev})' if prev is not None else '_next_lma_0'
    lines += [f'\t. = ALIGN({last}, 4096);', '\t_image_end = .;',
              '\t.bss (NOLOAD) : { *(.bss) }', '}']
    return '\n'.join(lines) + '\n'


def build():
    tc = toolchain()
    os.makedirs(BUILD, exist_ok=True)
    benches_inc, ovs = gen()
    with open(os.path.join(BUILD, 'suite.ld'), 'w') as f:
        f.write(linker_script(ovs))
    with open(os.path.join(HERE, 'harness.S')) as f:
        src = f.read()
    src = src.replace('\t.include "benches.inc"\n', benches_inc)
    with open(os.path.join(BUILD, 'harness.s'), 'w') as f:
        f.write(preprocess(src))
    run([os.path.join(tc, 'bfin-elf-as'), '-mcpu=bf706', '-I', BUILD, '-o',
         os.path.join(BUILD, 'suite.o'), os.path.join(BUILD, 'harness.s')])
    run([os.path.join(tc, 'bfin-elf-ld'), '--no-check-sections', '-T',
         os.path.join(BUILD, 'suite.ld'), '-o', os.path.join(BUILD, 'suite.elf'),
         os.path.join(BUILD, 'suite.o')])
    run([os.path.join(tc, 'bfin-elf-objcopy'), '-O', 'binary', '-R', '.bss',
         os.path.join(BUILD, 'suite.elf'), os.path.join(BUILD, 'suite.bin')])
    syms = {}
    for line in subprocess.check_output([os.path.join(tc, 'bfin-elf-nm'),
                                         os.path.join(BUILD, 'suite.elf')], text=True).splitlines():
        p = line.split()
        if len(p) == 3:
            syms[p[2]] = int(p[0], 16)
    info = dict(base=BASE, entry=syms['_suite_entry'], results=syms['_results'],
                presets=syms['_presets'], count=len(bx.BENCHES),
                size=os.path.getsize(os.path.join(BUILD, 'suite.bin')),
                bss_end=syms.get('_ddr_buf', 0) + 0x18000)
    with open(os.path.join(BUILD, 'suite.json'), 'w') as f:
        json.dump(info, f, indent=1)
    if info['bss_end'] > 0x8A000000:
        sys.exit('the image and its buffers pass the monitor heap top 0x8A000000')
    print('build/suite.bin: %d bytes, %d benchmarks, results at %#x'
          % (info['size'], info['count'], info['results']))
    return info


def run(cmd, **kw):
    r = subprocess.run(cmd, **kw)
    if r.returncode != 0:
        sys.exit('failed: ' + ' '.join(cmd))
    return r


def info():
    with open(os.path.join(BUILD, 'suite.json')) as f:
        return json.load(f)


def result_words(inf):
    return (RESULT_OFFS['R_BENCH'] + 16 * inf['count']) // 4


def parse_words(text, start):
    """`addr: value` lines into a list of words from `start`."""
    words = {}
    for line in text.splitlines():
        m = re.match(r'\s*([0-9a-fA-F]{8}):\s*([0-9a-fA-F]{8})\s*$', line)
        if m:
            words[int(m.group(1), 16)] = int(m.group(2), 16)
    n = len(words)
    return [words.get(start + 4 * i, 0) for i in range(n)]


def write_results(path, words, mode, source):
    w = lambda off: words[off // 4]  # noqa: E731
    lines = ['source %s' % source, 'mode %d' % mode, 'magic %#x' % w(0),
             'version %d' % w(4)]
    lines += ['%s %#010x' % (k[2:].lower(), w(RESULT_OFFS[k])) for k in HEADER_KEYS]
    cp = RESULT_OFFS['R_CPLB'] // 4
    for g, name in enumerate(('icplb_addr', 'icplb_data', 'dcplb_addr', 'dcplb_data')):
        lines.append('%s %s' % (name, ' '.join('%#010x' % x for x in words[cp + 16 * g: cp + 16 * g + 16])))
    for i, b in enumerate(bx.BENCHES):
        o = RESULT_OFFS['R_BENCH'] // 4 + 4 * i
        lines.append('bench %s %d %d %d %d' % (b['name'], *words[o:o + 4]))
    with open(path, 'w') as f:
        f.write('\n'.join(lines) + '\n')


def read_results(path):
    hdr, res = {}, {}
    with open(path) as f:
        for line in f:
            p = line.split()
            if not p:
                continue
            if p[0] == 'bench':
                res[p[1]] = tuple(int(x) for x in p[2:6])
            else:
                hdr[p[0]] = p[1:] if len(p) > 2 else p[1]
    return hdr, res


def presets_from(unit_file):
    """The unit's recorded CPLBs and cache controls as preset pairs, in the PRM's order: the
    descriptors, the default registers, then ICTL and DCTL (ENX left as it was)."""
    hdr, _ = read_results(unit_file)
    pairs = []
    for name, base in (('icplb_data', 0x1FC01200), ('icplb_addr', 0x1FC01100),
                       ('dcplb_data', 0x1FC00200), ('dcplb_addr', 0x1FC00100)):
        for i, v in enumerate(hdr[name]):
            pairs.append((base + 4 * i, int(v, 16)))
    pairs.append((0x1FC01010, int(hdr['icplb_dflt'], 16)))
    pairs.append((0x1FC00010, int(hdr['dcplb_dflt'], 16)))
    pairs.append((0x1FC01004, int(hdr['ictl'], 16)))
    pairs.append((0x1FC00004, int(hdr['dctl'], 16)))
    return pairs


def emu(mode, unit_file=None, out=None, report=False):
    inf = info()
    cmd = [os.environ.get('EMU_XY', 'emu-xy'), 'cost', 'call', os.path.join(BUILD, 'suite.bin'),
           '--base', hex(inf['base']), '--entry', hex(inf['entry']), '--arg', hex(mode),
           '--sp', '0x89ff0000', '--dump', '%#x:%d' % (inf['results'], result_words(inf))]
    if os.environ.get('EMU_XY') is None:
        root = os.path.dirname(os.path.dirname(HERE))
        cmd[:1] = ['cargo', 'run', '-q', '--release', '-p', 'cli', '--features',
                   'timing-fetch,timing-data', '--manifest-path', os.path.join(root, 'Cargo.toml'),
                   '--']
    if unit_file:
        pairs = presets_from(unit_file)
        cmd += ['--poke', '%#x=%d' % (inf['presets'], len(pairs))]
        for i, (a, v) in enumerate(pairs):
            cmd += ['--poke', '%#x=%#x' % (inf['presets'] + 4 + 8 * i, a),
                    '--poke', '%#x=%#x' % (inf['presets'] + 8 + 8 * i, v)]
    if report:
        cmd.append('--report')
    r = subprocess.run(cmd, capture_output=True, text=True)
    text = r.stdout + r.stderr
    if r.returncode != 0:
        print(text[:3000])
        sys.exit('emu-xy: the suite did not return')
    print(text.splitlines()[0])
    words = parse_words(text, inf['results'])
    out = out or os.path.join(BUILD, 'emu-%s.txt' % MODES.get(mode, mode))
    write_results(out, words, mode, 'emu-xy')
    if report:
        with open(out + '.report', 'w') as f:
            f.write(text)
    print('wrote', out)
    return out


def mon_cmd(args):
    mon = os.environ.get('TESTOS_MON')
    if not mon:
        wb = os.environ.get('WAFFLE_BOOT_DIR')
        if not wb:
            sys.exit('set WAFFLE_BOOT_DIR (a waffle-boot checkout) or TESTOS_MON (testos_mon.py)')
        mon = os.path.join(wb, 'tools', 'testos_mon.py')
    port = ['--port', os.environ['TESTOS_PORT']] if os.environ.get('TESTOS_PORT') else []
    return ['python3', '-I', mon] + port + args


CORE = {'master': ('load', 'run', 'rd'), 'slave': ('sload', 'srun', 'srd')}


def mon_read(addr, words, core='master'):
    """`words` words from `core` at `addr`, by the monitor's rd or srd (60 a call: a reply is
    one frame)."""
    text = ''
    for off in range(0, words, 60):
        n = min(60, words - off)
        text += subprocess.check_output(mon_cmd([CORE[core][2], hex(addr + 4 * off), str(n)]),
                                        text=True)
    return parse_words(text, addr)


def unit(mode, out=None, one=False, core='master', load=True):
    """Run on a unit's `core`: the master through the test OS's monitor (load, run, rd), the
    slave through its bridge (sload, srun, srd; waffle-boot's test OS with the slave run)."""
    inf = info()
    ld, rn, _ = CORE[core]
    sfx = '' if core == 'master' else '-slave'
    run(mon_cmd(['ping']))
    if load:
        run(mon_cmd([ld, hex(inf['base']), os.path.join(BUILD, 'suite.bin')]))
    # The configuration first (a run that stops after stage 2): kept even if a benchmark hangs.
    run(mon_cmd([rn, hex(inf['entry']), hex(mode | 0x10 | 2 << 16), '3000']))
    cfg = mon_read(inf['results'], result_words(inf), core)
    write_results(os.path.join(BUILD, f'unit{sfx}-config.txt'), cfg, mode,
                  f'unit {core}, configuration only')
    print('wrote', os.path.join(BUILD, f'unit{sfx}-config.txt'))
    if one:
        # One benchmark per call: a fault loses only that one, and names it.
        words = None
        for i, b in enumerate(bx.BENCHES):
            print('%3d %s' % (i, b['name']), flush=True)
            run(mon_cmd([rn, hex(inf['entry']), hex(mode | 8 | i << 8), '5000']))
            w = mon_read(inf['results'], result_words(inf), core)
            if words is None:
                words = w
            o = RESULT_OFFS['R_BENCH'] // 4 + 4 * i
            words[o:o + 4] = w[o:o + 4]
    else:
        run(mon_cmd([rn, hex(inf['entry']), hex(mode), '10000']))
        words = mon_read(inf['results'], result_words(inf), core)
    out = out or os.path.join(BUILD, 'unit%s-%s.txt' % (sfx, MODES.get(mode, mode)))
    write_results(out, words, mode, 'unit ' + core)
    print('wrote', out)
    return out


def delta(r, b):
    """Cycles per pattern beyond the control, from the least counts."""
    if r is None:
        return None
    _, kmin, _, cmin = r
    return (kmin - cmin) / (b['iters'] * b['k'])


def fmt(x):
    return '-' if x is None else ('%.2f' % x).rstrip('0').rstrip('.')


def compare(emu_file, unit_file=None, markdown=False):
    eh, er = read_results(emu_file)
    uh, ur = read_results(unit_file) if unit_file else ({}, {})
    rows = []
    for b in bx.BENCHES:
        e = delta(er.get(b['name']), b)
        u = delta(ur.get(b['name']), b) if unit_file else None
        rows.append((b['rule'], b['name'], b['prm'], e, u,
                     None if (e is None or u is None) else e - u, b['note']))
    head = ('rule', 'benchmark', 'PRM', 'emu-xy', 'unit', 'emu-unit', 'what')
    if markdown:
        out = ['| ' + ' | '.join(head) + ' |', '|' + ' --- |' * len(head)]
        out += ['| `%s` | %s | %s | %s | %s | %s | %s |' % (r[0], r[1], fmt(r[2]), fmt(r[3]),
                                                            fmt(r[4]), fmt(r[5]), r[6])
                for r in rows]
    else:
        out = ['%-22s %-24s %6s %8s %8s %8s  %s' % head]
        out += ['%-22s %-24s %6s %8s %8s %8s  %s' % (r[0], r[1], fmt(r[2]), fmt(r[3]), fmt(r[4]),
                                                    fmt(r[5]), r[6]) for r in rows]
    cfg = ['# %s: mode %s, SYSCFG %s, BP_CFG %s, ICTL %s, DCTL %s' %
           (n, h.get('mode'), h.get('syscfg_run'), h.get('bpcfg_run'), h.get('ictl_run'),
            h.get('dctl_run')) for n, h in (('emu-xy', eh), ('unit', uh)) if h]
    return '\n'.join(cfg + [''] + out) + '\n'


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    ap.add_argument('cmd', choices=['build', 'emu', 'unit', 'compare', 'all'])
    ap.add_argument('files', nargs='*')
    ap.add_argument('--mode', type=lambda s: int(s, 0), default=3)
    ap.add_argument('--unit', help='a unit results file (emu: replay its configuration)')
    ap.add_argument('--out')
    ap.add_argument('--one', action='store_true', help='unit: one benchmark per call')
    ap.add_argument('--core', choices=['master', 'slave'], default='master',
                    help='unit: which processor (the slave needs the test OS with srun)')
    ap.add_argument('--no-load', action='store_true', help='unit: the image is loaded already')
    ap.add_argument('--markdown', action='store_true')
    ap.add_argument('--report', action='store_true', help='emu: keep the cost report')
    a = ap.parse_args()
    if a.cmd == 'build':
        build()
    elif a.cmd == 'emu':
        emu(a.mode, a.unit, a.out, a.report)
    elif a.cmd == 'unit':
        unit(a.mode, a.out, a.one, a.core, not a.no_load)
    elif a.cmd == 'compare':
        sys.stdout.write(compare(a.files[0], a.files[1] if len(a.files) > 1 else None, a.markdown))
    elif a.cmd == 'all':
        build()
        for m in MODES:
            uf = None
            if a.unit:
                uf = a.unit.replace('{mode}', MODES[m])
                if not os.path.exists(uf):
                    uf = None
            ef = emu(m, uf)
            text = compare(ef, uf, a.markdown)
            out = os.path.join(BUILD, 'compare-%s.%s' % (MODES[m], 'md' if a.markdown else 'txt'))
            with open(out, 'w') as f:
                f.write(text)
            print('wrote', out)


if __name__ == '__main__':
    main()
