#!/usr/bin/env python3
"""Extract the ADSP-BF70x system register list from a text rendering of ADI's hardware reference.

    python3 -I tools/hw-sweep/hrm_extract.py HRM.txt [--out tools/hw-sweep/hrm_registers.tsv]

HRM.txt is the hardware reference ("ADSP-BF70x Blackfin+ Processor Hardware Reference") as plain
text, one PDF page after another (the maintainers' copy is made with a PDF-to-text tool). The
manual is ADI's and is not in this repository; only the facts below are written out:

    addr  width  width_from  instance  name  reset

- addr, name, instance: from Appendix A ("ADSP-BF70x Register List"), one row per address and
  name, the instance being the table's ("Table A-n: ADSP-BF70x <instance> MMR Register
  Addresses"). Two names at one address (USB0's host and peripheral views) are two rows.
- reset: the register's reset value from Appendix A's "Reset Value" column (hex). The text has
  the column's values apart from their addresses (a page's addresses, then its values), but in
  the same order over the whole appendix, so the n-th value is the n-th address's; the
  extraction refuses to write anything when the two counts differ.
- width: the register's width in bits, 8, 16 or 32. Appendix A gives none, so it is taken, in
  this order, from
  - `figure`: the register's diagram in its chapter ("<generic name> Register Diagram"), whose
    highest bit number gives the width (7: 8 bits, 15: 16 bits, else 32). The diagrams use the
    generic name (USB_FADDR for USB0_FADDR, DMA_CFG for DMA3_CFG): the instance number is taken
    out to find it.
  - `align`: the address's alignment where no diagram is found (an odd address: 8, an address
    2 past a word: 16).
  - `assumed`: 32, for an aligned address with no diagram found.

The text has the table's lines in several orders (a table that runs over a page can come out
with its addresses first and its values later), so only `0x2xxxxxxx NAME` pairs are taken, and a
name broken by a hyphen at the end of a line is joined.
"""
import argparse
import os
import re
import sys

APPENDIX = 'Appendix A ADSP-BF70x Register List'
TABLE = re.compile(r'Table A-\d+: ADSP-BF70x (\w+) MMR Register Addresses')
# A name broken at a line's end: with a hyphen, or with none when the rest is alone on the next
# line and has no lower-case letter outside an index (`T[n]`, not a word of the description).
PAIR = re.compile(r'\b0x(2[0-9A-F]{7})\s+([A-Z][A-Za-z0-9_\[\]]*)'
                  r'(-\n([A-Za-z0-9_\[\]]+)|\n((?:[A-Z0-9_]|\[[nN]+\])+)(?=\n))?')
FIGURE = re.compile(r'^Figure \d+-\d+: (\S+) Register Diagram\s*$')
BITNO = re.compile(r'^([0-9]|[12][0-9]|3[01])$')


def appendix(text):
    i = text.find(APPENDIX)
    if i < 0:
        sys.exit('no "%s" in the text' % APPENDIX)
    return text[:i], text[i:]


def registers(app):
    """[(addr, instance, name)] from Appendix A."""
    rows = set()
    marks = [(m.start(), m.group(1)) for m in TABLE.finditer(app)]
    if not marks:
        sys.exit('no Appendix A tables found')
    for k, (start, inst) in enumerate(marks):
        end = marks[k + 1][0] if k + 1 < len(marks) else len(app)
        for m in PAIR.finditer(app, start, end):
            name = m.group(2) + (m.group(4) or m.group(5) or '')
            rows.add((int(m.group(1), 16), inst, name))
    return sorted(rows)


VALUE = re.compile(r'\b0x([0-9A-F]{8})\b')


def reset_values(app):
    """[(addr, name, reset)] in the appendix's order: each `0x2xxxxxxx NAME` pair takes the
    next hex word that is not itself an address of a pair."""
    marks = [m.start() for m in TABLE.finditer(app)]
    start = marks[0]
    pairs, starts = [], set()
    for m in PAIR.finditer(app, start):
        pairs.append((int(m.group(1), 16), m.group(2) + (m.group(4) or m.group(5) or '')))
        starts.add(m.start())
    values = [int(m.group(1), 16) for m in VALUE.finditer(app, start) if m.start() not in starts]
    if len(values) != len(pairs):
        sys.exit('%d addresses but %d reset values: the column cannot be paired'
                 % (len(pairs), len(values)))
    return [(a, n, v) for (a, n), v in zip(pairs, values)]


def diagram_widths(body):
    """{generic name: width} from the chapters' register diagrams."""
    lines = body.split('\n')
    widths = {}
    last = 0
    for i, line in enumerate(lines):
        m = FIGURE.match(line.strip())
        if not m:
            continue
        top = -1
        for j in range(max(last, i - 120), i):
            b = BITNO.match(lines[j].strip())
            if b:
                top = max(top, int(b.group(1)))
        last = i + 1
        if top < 0:
            continue
        w = 8 if top <= 7 else 16 if top <= 15 else 32
        widths.setdefault(m.group(1), w)
    return widths


def generic(name, inst):
    """The diagram's name for an instance's register: the instance's number (or PORTA's letter)
    taken out of the prefix."""
    base = re.sub(r'\d+$', '', inst)
    if inst.startswith('PORT') and len(inst) == 5:
        base = 'PORT'
    if name.startswith(inst + '_'):
        return base + name[len(inst):]
    return name


def width_of(addr, name, inst, widths):
    g = generic(name, inst)
    cands = [g, g.replace('[N]', '[n]'), g.replace('[n]', '[N]'), re.sub(r'\d+$', '[n]', g),
             re.sub(r'\d+', '[n]', g)]
    for c in cands:
        if c in widths:
            w = widths[c]
            # A diagram never makes a register wider than its address allows.
            if addr % 2 and w != 8:
                break
            if addr % 4 == 2 and w == 32:
                break
            return w, 'figure'
    if addr % 2:
        return 8, 'align'
    if addr % 4 == 2:
        return 16, 'align'
    return 32, 'assumed'


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    ap.add_argument('hrm', help='the hardware reference as text')
    ap.add_argument('--out', default=os.path.join(os.path.dirname(os.path.abspath(__file__)),
                                                  'hrm_registers.tsv'))
    a = ap.parse_args()
    with open(a.hrm, encoding='utf-8', errors='replace') as f:
        text = f.read()
    body, app = appendix(text)
    rows = registers(app)
    resets = {}
    for addr, name, v in reset_values(app):
        if resets.setdefault((addr, name), v) != v:
            sys.exit('%08x %s: two reset values' % (addr, name))
    widths = diagram_widths(body)
    out = ['# hw-sweep register list: ADSP-BF70x system MMRs (HRM Appendix A), made by',
           '# tools/hw-sweep/hrm_extract.py. Facts only: address, width, where the width came',
           '# from, instance, name, reset value (Appendix A). Width sources: figure (the',
           '# chapter\'s register diagram), align (the address\'s alignment), assumed (32, no',
           '# evidence).',
           'addr\twidth\twidth_from\tinstance\tname\treset']
    for addr, inst, name in rows:
        w, src = width_of(addr, name, inst, widths)
        v = resets.get((addr, name))
        out.append('%08x\t%d\t%s\t%s\t%s\t%s' % (addr, w, src, inst, name,
                                                 '-' if v is None else '%08x' % v))
    with open(a.out, 'w', newline='\n') as f:
        f.write('\n'.join(out) + '\n')
    insts = sorted({r[1] for r in rows})
    by = {}
    for addr, inst, name in rows:
        w, src = width_of(addr, name, inst, widths)
        by[src] = by.get(src, 0) + 1
    print('%s: %d rows, %d distinct addresses, %d instances; widths: %s'
          % (a.out, len(rows), len({r[0] for r in rows}), len(insts),
             ', '.join('%s %d' % kv for kv in sorted(by.items()))))


if __name__ == '__main__':
    main()
