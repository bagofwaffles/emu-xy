#!/usr/bin/env python3
"""test_sweep.py: tests of sweep.py with small made-up files: the write table's checker, the read
classes, the plan's segments, the frames, the records' expansion and the comparison with its
known list. Nothing here needs a toolchain, an emulator or a unit.

    python3 -I tools/hw-sweep/test_sweep.py
"""
import os
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True  # no __pycache__ beside the tools

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import sweep  # noqa: E402

HEAD = '# hw-sweep 1\n# side %s\n# core master\n# point p2-monitor\n# pass read\n' \
       'addr\twidth\tstep\tresult\tvalue\tclass\n'


def write(dirname, name, text):
    p = os.path.join(dirname, name)
    with open(p, 'w') as f:
        f.write(text)
    return p


class Tables(unittest.TestCase):
    def test_register_list(self):
        regs = sweep.registers()
        self.assertEqual(len({a for a, _, _, _ in regs}), 3000)
        self.assertEqual(len({i for _, _, i, _ in regs}), 77)
        by = {(a, n): w for a, w, _, n in regs}
        self.assertEqual(by[(0x200D0000, 'USB0_FADDR')], 8)
        self.assertEqual(by[(0x200D0002, 'USB0_INTRTX')], 16)
        self.assertEqual(by[(0x2005F020, 'UART0_RBR')], 32)
        for a, w, _, _ in regs:
            self.assertEqual(a % (w // 8), 0, 'a register at its own alignment')

    def test_writes_refuse_otp_and_flash(self):
        bad = sweep.check_writes([(0x20075004, 4), (0x20057050, 4), (0x40000000, 4)], 'master')
        self.assertEqual([a for a, _, _ in bad], [0x20075004, 0x20057050, 0x40000000])
        self.assertIn('OTP', bad[0][2])
        self.assertIn('flash', bad[1][2])

    def test_writes_deny_by_default_and_tier_1(self):
        # a TIMER0 timer's period (tier 1) is allowed; an address on no row is not
        self.assertEqual(sweep.check_writes([(0x20043068, 4)], 'master'), [])
        bad = sweep.check_writes([(0x20070000, 4)], 'master')    # CNT0: on no row
        self.assertEqual(bad[0][2], 'not on the allow list')
        # tier 1 is the master's: the slave allows nothing yet
        self.assertTrue(sweep.check_writes([(0x20043068, 4)], 'slave'))

    def test_writes_narrowest_allow_and_deny_wins(self):
        w = sweep.ranges(os.path.join(HERE, 'writes.tsv'), 'master')
        rule, _ = sweep.write_rule(w, 0x2007C008)          # DMA0 CFG: its own masked row
        self.assertEqual(rule, 'allow-masked')
        rule, _ = sweep.write_rule(w, 0x2007C004)          # DMA0 ADDRSTART: the block's row
        self.assertEqual(rule, 'allow')
        rule, row = sweep.write_rule(w, 0x20080008)        # DMA4 CFG: the bridge, denied
        self.assertEqual(rule, 'deny')
        self.assertIn('bridge', row['reason'])

    def test_read_classes(self):
        c = sweep.ranges(os.path.join(HERE, 'reads.tsv'), 'master')
        self.assertEqual(sweep.read_class(c, 0x200D0020, 4)[0], 'skip')       # USB0 FIFO0
        self.assertEqual(sweep.read_class(c, 0x200D0000, 4)[0], 'skip')       # covers INTRTX
        self.assertEqual(sweep.read_class(c, 0x200D0000, 1)[0], 'live')       # FADDR alone
        self.assertEqual(sweep.read_class(c, 0x200D128C, 4)[0], 'labelled')   # RTC0 STAT
        self.assertEqual(sweep.read_class(c, 0x200D1280, 4)[0], 'masked')     # RTC0 CLK
        self.assertEqual(sweep.read_class(c, 0x20043068, 4)[0], None)         # a timer's PER
        cs = sweep.ranges(os.path.join(HERE, 'reads.tsv'), 'slave')
        self.assertEqual(sweep.read_class(cs, 0x200D0000, 1)[0], None)        # no host there
        self.assertEqual(sweep.read_class(cs, 0x20076030, 4)[0], 'masked')    # MSI0 RESP0


class Plan(unittest.TestCase):
    def test_segments(self):
        lst = [(0x100, 4, None, None), (0x104, 4, None, None), (0x108, 4, None, None),
               (0x10C, 4, 'skip', None), (0x110, 2, None, None), (0x112, 2, None, None),
               (0x120, 4, 'live', None), (0x130, 4, None, None)]
        self.assertEqual(sweep.segments(lst), [(0x100, 3, 4, 4), (0x110, 2, 2, 2),
                                               (0x120, 2, 4, 0x10)])

    def test_page_word_by_word_with_registers_at_their_widths(self):
        regs = [(0x200D0000, 8, 'USB0', 'A'), (0x200D0001, 8, 'USB0', 'B'),
                (0x200D0002, 16, 'USB0', 'C'), (0x200D0010, 32, 'USB0', 'D')]
        blocks = sweep.probes('master', regs=regs)
        name, lst = blocks[0]
        self.assertEqual(name, 'page 200d0000')
        got = [(a, n) for a, n, _, _ in lst[:6]]
        self.assertEqual(got, [(0x200D0000, 1), (0x200D0001, 1), (0x200D0002, 2),
                               (0x200D0004, 4), (0x200D0008, 4), (0x200D000C, 4)])
        self.assertEqual(len(lst), 1024 + 2)
        # INTRTX at +2 reads to clear: skipped on the master
        self.assertEqual(lst[2][2], 'skip')

    def test_the_plan_never_reads_otp(self):
        for _, lst in sweep.probes('master'):
            for a, n, c, _ in lst:
                if 0x20075000 <= a <= 0x20075FFF:
                    self.assertEqual(c, 'skip')


class Frames(unittest.TestCase):
    def test_the_bench_ping(self):
        # waffle-boot's bench scenario test_os_mon sends this ping
        self.assertEqual(sweep.frame(bytes([0]), 1).hex(), '0521017d0102c700')
        seq, ident, payload = sweep.unframe(bytes.fromhex('0212037d0506314e4f4dc1'))
        self.assertEqual((ident, payload), (0x7D, b'\x00' + b'1NOM'))

    def test_replies_pair_in_order(self):
        with tempfile.TemporaryDirectory() as d:
            a = sweep.frame(bytes([0]), 5).hex()
            b = sweep.frame(bytes([0]), 6).hex()
            r1 = sweep.frame(b'\x00ONE', 1, route=0x12).hex()
            r2 = sweep.frame(b'\x00TWO', 2, route=0x12).hex()
            log = write(d, 'cdc.log', '1 tx cdc %s\n2 tx cdc %s\n3 rx cdc %s\n4 rx cdc %s\n'
                        % (a, b, r1[:6], r1[6:] + r2))
            pairs = sweep.replies(log)
            self.assertEqual([p[1] for p in pairs], [b'\x00ONE', b'\x00TWO'])


class Records(unittest.TestCase):
    def test_runs_expand_over_the_blocks_probes(self):
        blocks = [('b0', [(0x100, 4, None, None), (0x104, 4, 'skip', {'reason': 'x'}),
                          (0x108, 4, None, None), (0x10C, 4, 'masked', {'reason': 'y'})]),
                  ('b1', [(0x200, 2, None, None), (0x202, 2, 'live', {'reason': 'z'})])]
        recs = [(0x100, 2, 0, sweep.ST_OK, 7, 7), (0x10C, 1, 0, sweep.ST_OK, 9, 9),
                (0, 3, 0, sweep.ST_BLOCK, 0, 0),
                (0x200, 1, 0x23, sweep.ST_EXC, 0, 0), (0x202, 1, 0, sweep.ST_OK, 1, 2),
                (1, 2, 0, sweep.ST_BLOCK, 0, 0)]
        rows = sweep.rows_from(blocks, recs)
        self.assertEqual(rows, [
            (0x100, 4, 'r', 'ok', '00000007', []),
            (0x104, 4, 'r', 'skipped', '-', ['reason=skip']),
            (0x108, 4, 'r', 'ok', '00000007', []),
            (0x10C, 4, 'r', 'masked', '-', ['reason=masked']),
            (0x200, 2, 'r', 'exc23', '-', []),
            (0x202, 2, 'r', 'ok', '0001', ['live', 'second=0002', 'expect=live'])])

    def test_a_block_that_never_returned_is_a_hang(self):
        blocks = [('b0', [(0x100, 4, None, None)])]
        self.assertEqual(sweep.rows_from(blocks, [])[0][3], 'hang')


class Compare(unittest.TestCase):
    UNIT = HEAD % 'unit' + (
        '20000000\t32\tr\tok\t00000001\tchain=untouched\n'
        '20000004\t32\tr\tok\t00000010\tchain=written\n'
        '20000008\t32\tr\texc23\t-\t-\n'
        '2000000c\t32\tr\tok\t00000005\tlive\n'
        '20000010\t32\tr\tmasked\t-\treason=masked\n'
        '20000014\t32\tr\tok\t0000ffff\t-\n')
    EMU = HEAD % 'emu' + (
        '20000000\t32\tr\tok\t00000000\temu=unmapped\n'
        '20000004\t32\tr\tok\t00000010\temu=device:x\n'
        '20000008\t32\tr\tok\t00000000\temu=unmapped\n'
        '2000000c\t32\tr\tok\t00000005\t-\n'
        '20000010\t32\tr\tmasked\t-\treason=masked\n'
        '20000014\t32\tr\tok\t0000ffff\t-\n')
    KNOWN = 'addr\twidth\tkind\tmask\treason\tremoves\n'

    def files(self, d, known_rows):
        u = write(d, 'unit.tsv', self.UNIT)
        e = write(d, 'emu.tsv', self.EMU)
        k = write(d, 'known.tsv', self.KNOWN + ''.join(r + '\n' for r in known_rows))
        return u, e, k

    def test_kinds(self):
        with tempfile.TemporaryDirectory() as d:
            up, ep, _ = self.files(d, [])
            diffs = sweep.differences(sweep.read_records(up)[1], sweep.read_records(ep)[1])
        self.assertEqual([(a, k, m) for a, _, _, k, m, _, _ in diffs],
                         [(0x20000000, 'reset value', 1), (0x20000008, 'fault', 0),
                          (0x2000000C, 'live', 0)])

    def test_unlisted_fails_listed_passes(self):
        rows = ['20000000\t32\treset value\t1\tno model yet\ta model',
                '20000008\t32\tfault\t*\tholes do not fault\tstrict policy',
                '2000000c\t32\tlive\t*\ta counter\ta model']
        with tempfile.TemporaryDirectory() as d:
            up, ep, kp = self.files(d, rows[:2])
            text, ok = sweep.report(up, ep, kp)
            self.assertFalse(ok, 'the live difference is not listed')
            self.assertIn('| 2000000c | 32 | r | live | 00000005 | 00000005 | no |', text)
            up, ep, kp = self.files(d, rows)
            _, ok = sweep.report(up, ep, kp)
            self.assertTrue(ok)

    def test_a_mask_too_narrow_does_not_cover(self):
        rows = ['20000000\t32\treset value\t2\twrong bit\t-',
                '20000008\t32\tfault\t*\t-\t-', '2000000c\t32\tlive\t*\t-\t-']
        with tempfile.TemporaryDirectory() as d:
            up, ep, kp = self.files(d, rows)
            text, ok = sweep.report(up, ep, kp)
            self.assertFalse(ok)
            self.assertIn('Known entries that no longer differ', text)

    def test_a_stale_entry_fails(self):
        rows = ['20000000\t32\treset value\t1\t-\t-', '20000008\t32\tfault\t*\t-\t-',
                '2000000c\t32\tlive\t*\t-\t-',
                '20000014\t32\tvalue\tffff\tfixed long ago\t-']
        with tempfile.TemporaryDirectory() as d:
            up, ep, kp = self.files(d, rows)
            text, ok = sweep.report(up, ep, kp)
            self.assertFalse(ok)
            self.assertIn('20000014 32 value: fixed long ago', text)

    def test_the_committed_known_list_parses(self):
        self.assertEqual(sweep.read_known(os.path.join(HERE, 'known.tsv')), [])


if __name__ == '__main__':
    unittest.main()
