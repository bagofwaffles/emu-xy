#!/usr/bin/env python3
"""test_sweep.py: tests of sweep.py with small made-up files: the write table's checker, the read
classes, the plan's segments, the frames, the records' expansion, the comparison with its known
list, and the session driver against a stand-in monitor (FakeMonitor). Nothing here needs a
toolchain, an emulator or a unit; with WAFFLE_BOOT_DIR set, one test imports testos_mon.py.

    python3 -I tools/hw-sweep/test_sweep.py
"""
import argparse
import contextlib
import hashlib
import io
import json
import os
import re
import struct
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
        bad = sweep.check_writes([(0x20070014, 4)], 'master')    # CNT0_CNTR: on no row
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


class RamBoot(unittest.TestCase):
    def frames(self, approve_state, ram_status=0, hello=True):
        hl = sweep.HOSTLINK_ID
        out = [(1, 'tx', 1, hl, bytes([0x00, 1, 3])), (2, 'tx', 2, hl, bytes([0x02, 2]))]
        if hello:
            out.append((3, 'rx', 0, hl, bytes([0x00, 1, 0]) + b'WBHL'))
        out += [(4, 'rx', 1, hl, bytes([0x02, 2, 0, approve_state])),
                (5, 'tx', 3, hl, bytes([0x21, 3]) + bytes(36)),
                (6, 'rx', 2, hl, bytes([0x21, 3, ram_status])),
                (7, 'rx', 3, hl, bytes([0x7F, 0, 0, 1])),            # an event: not a reply
                (8, 'tx', 4, hl, bytes([0x20, 6, 7]))]                # RUN 07, no reply
        return out

    def test_the_menu_keys_are_the_number_keys(self):
        # 0.9.60's view takes M1 to M4 (0x06 to 0x09) as tabs: the digits are sound keys 1 to 8
        self.assertEqual([k for _, k in sweep.MENU_KEYS], [0x0f, 0x0e, 0x15, 0x10, 0x11])

    def test_a_good_ram_boot(self):
        self.assertIsNone(sweep.ram_boot_problem(self.frames(sweep.HL_NO_HOLD)))

    def test_approve_pending_names_the_menu(self):
        why = sweep.ram_boot_problem(self.frames(1))
        self.assertIn('"pending"', why)
        self.assertIn('Host link without hold', why)

    def test_a_refused_call_and_no_hello(self):
        self.assertIn('RAM_OPEN answered status 2',
                      sweep.ram_boot_problem(self.frames(sweep.HL_NO_HOLD, ram_status=2)))
        self.assertIn('HELLO had no reply',
                      sweep.ram_boot_problem(self.frames(sweep.HL_NO_HOLD, hello=False)))


class BoardFile(unittest.TestCase):
    def test_strict_keys_reach_the_board_only_when_given(self):
        self.assertNotIn('[strict]', sweep.board_file('b.ldr', 't.ldr', 1_000_000_000))
        sweep.STRICT_KEYS.append('gp_timer_hardware = true')
        try:
            text = sweep.board_file('b.ldr', 't.ldr', 1_000_000_000)
        finally:
            sweep.STRICT_KEYS.clear()
        lines = text.splitlines()
        i = lines.index('[strict]')
        self.assertEqual(lines[i + 1], 'gp_timer_hardware = true')


class KnownSettings(unittest.TestCase):
    """A known list's `setting` column: an entry for `reference-compatible` or `hardware-true`
    holds only for an emulator record of that setting, an empty one for both."""

    def test_the_setting_comes_from_the_records_header(self):
        self.assertEqual(sweep.known_setting({'setting': 'hardware-true'}), 'hardware-true')
        self.assertEqual(sweep.known_setting({'setting': 'reference-compatible',
                                              'strict': 'hardware_true=false'}),
                         'reference-compatible')
        # a record from before the header: the old default was the reference's readings
        self.assertEqual(sweep.known_setting({}), 'reference-compatible')
        self.assertEqual(sweep.known_setting({'strict': 'gp_timer_hardware=true'}),
                         'reference-compatible')
        self.assertEqual(sweep.known_setting({'strict': 'hardware_true=true'}), 'hardware-true')

    def test_the_current_setting_follows_the_strict_keys(self):
        self.assertEqual(sweep.current_setting(), 'hardware-true')
        sweep.STRICT_KEYS.append('hardware_true = false')
        try:
            self.assertEqual(sweep.current_setting(), 'reference-compatible')
            meta = sweep.emu_meta({'sha': 'x'}, os.devnull, os.devnull, 'ram-boot')
        finally:
            sweep.STRICT_KEYS.clear()
        self.assertEqual((meta['setting'], meta['strict']),
                         ('reference-compatible', 'hardware_true=false'))
        meta = sweep.emu_meta({'sha': 'x'}, os.devnull, os.devnull, 'ram-boot')
        self.assertEqual(meta['setting'], 'hardware-true')
        self.assertNotIn('strict', meta)

    def test_the_stage_pass_names_its_setting(self):
        spec = sweep.stage_spec('bootloader', 'master')
        self.assertNotIn('setting', sweep.stage_meta(spec))
        meta = sweep.stage_meta(spec, 'emu', bootloader=os.devnull)
        self.assertEqual(meta['setting'], 'hardware-true')
        self.assertNotIn('strict', meta)
        sweep.STRICT_KEYS.append('hardware_true = false')
        try:
            meta = sweep.stage_meta(spec, 'emu', bootloader=os.devnull)
        finally:
            sweep.STRICT_KEYS.clear()
        self.assertEqual((meta['setting'], meta['strict']),
                         ('reference-compatible', 'hardware_true=false'))

    def test_entries_hold_under_their_setting(self):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, 'known.tsv')
            with open(p, 'w') as f:
                f.write('addr\twidth\tkind\tmask\treason\tremoves\tsetting\n'
                        '100\t32\tvalue\t1\tboth\t-\t\n'
                        '104\t32\tvalue\t1\treference\t-\treference-compatible\n'
                        '108\t32\tvalue\t1\tunit\t-\thardware-true\n')
            name = lambda rows: [r[4] for r in rows]
            self.assertEqual(name(sweep.read_known(p)), ['both', 'reference', 'unit'])
            self.assertEqual(name(sweep.read_known(p, 'reference-compatible')),
                             ['both', 'reference'])
            self.assertEqual(name(sweep.read_known(p, 'hardware-true')), ['both', 'unit'])
            for bad in ('hardware', 'default'):
                with open(p, 'w') as f:
                    f.write('addr\twidth\tkind\tmask\treason\tremoves\tsetting\n'
                            '10c\t32\tvalue\t1\tbad\t-\t%s\n' % bad)
                with self.assertRaises(ValueError):
                    sweep.read_known(p)

    def test_reference_compatible_reaches_the_board(self):
        self.assertNotIn('[strict]', sweep.board_file('b.ldr', 't.ldr', 1_000_000_000))
        sweep.STRICT_KEYS.append('hardware_true = false')
        try:
            text = sweep.board_file('b.ldr', 't.ldr', 1_000_000_000)
        finally:
            sweep.STRICT_KEYS.clear()
        lines = text.splitlines()
        self.assertEqual(lines[lines.index('[strict]') + 1], 'hardware_true = false')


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

    def test_a_range_entry_covers_its_words_and_stride(self):
        self.assertEqual(sweep.known_addrs('20000000-2000000c'), (0x20000000, 0x2000000C, 4))
        self.assertEqual(sweep.known_addrs('20000000-20000010/10'), (0x20000000, 0x20000010, 16))
        self.assertTrue(sweep.known_covers((0x20000000, 0x20000010, 16), 0x20000010))
        self.assertFalse(sweep.known_covers((0x20000000, 0x20000010, 16), 0x20000008))
        with self.assertRaises(ValueError):
            sweep.known_addrs('20000000-20000006')
        rows = ['20000000\t32\treset value\t1\t-\t-',
                '20000008-2000000c\t32\tfault\t*\tthe page\t-',
                '2000000c\t32\tlive\t*\t-\t-']
        with tempfile.TemporaryDirectory() as d:
            up, ep, kp = self.files(d, rows)
            _, ok = sweep.report(up, ep, kp)
            self.assertTrue(ok, 'a range covers the fault at its first word')
            up, ep, kp = self.files(d, rows + ['20000014-20000020/c\t32\tvalue\t*\tgone\t-'])
            text, ok = sweep.report(up, ep, kp)
            self.assertFalse(ok, 'a range that covers nothing is stale')
            self.assertIn('20000014-20000020/c 32 value: gone', text)

    def test_the_committed_known_lists_parse(self):
        for name in ('known.tsv', 'known-dense.tsv', 'known-fault-status.tsv', 'known-mask.tsv'):
            known = sweep.read_known(os.path.join(HERE, name))
            self.assertTrue(known, name)
            for addrs, w, kind, _, reason, removes in known:
                self.assertIn(kind, ('value', 'live', 'fault', 'reset value', 'chain value',
                                     'coverage', 'missing'))
                self.assertTrue(reason and removes,
                                '%s %08x has a reason and a removal' % (name, addrs[0]))


class Derived(unittest.TestCase):
    """mask, read-faults and reset-values: the files made from a unit's record file."""
    UNIT = ('# hw-sweep 1\n# side unit\n# core master\n# point p2-monitor\n# pass read\n'
            '# chain first-stage=f\n'
            'addr\twidth\tstep\tresult\tvalue\tclass\n'
            '20000000\t32\tr\tok\t00000020\t-\n'
            '20000004\t32\tr\texc2e\t-\t-\n'
            '20000008\t32\tr\texc2e\t-\t-\n'
            '2000000c\t32\tr\tok\t00000007\t-\n'
            '20000010\t32\tr\tok\t12345678\t-\n'
            '20001000\t32\tr\texc2e\t-\t-\n')
    EMU = ('# hw-sweep 1\n# side emu\n# core master\n# point p2-monitor\n# pass read\n'
           'addr\twidth\tstep\tresult\tvalue\tclass\n'
           '20000000\t32\tr\tok\t00000000\temu=unmapped\n'
           '20000004\t32\tr\texc2e\t-\t-\n'
           '20000008\t32\tr\texc2e\t-\t-\n'
           '2000000c\t32\tr\tok\t00000000\temu=device:x\n'
           '20000010\t32\tr\tok\t00000000\temu=unmapped\n'
           '20001000\t32\tr\texc2e\t-\t-\n')
    REGS = ('addr\twidth\twidth_from\tinstance\tname\treset\n'
            '20000000\t32\tfigure\tX0\tX0_REVID\t00000020\n'
            '2000000c\t32\tfigure\tX0\tX0_STAT\t00000007\n'
            '20000010\t32\tfigure\tX0\tX0_DATA\t00000000\n')

    def test_read_faults_merge_words_and_take_a_lone_probe_page_whole(self):
        with tempfile.TemporaryDirectory() as d:
            up = write(d, 'unit.tsv', self.UNIT)
            regs = sweep.registers(write(d, 'regs.tsv', self.REGS))
            self.assertEqual(sweep.read_fault_ranges(up, regs),
                             [(0x20000004, 0x2000000B), (0x20001000, 0x20001FFF)])

    def test_reset_values_need_the_manual_the_unit_and_storage(self):
        with tempfile.TemporaryDirectory() as d:
            up = write(d, 'unit.tsv', self.UNIT)
            ep = write(d, 'emu.tsv', self.EMU)
            rp = write(d, 'regs.tsv', self.REGS)
            # X0_STAT: a device gives it; X0_DATA: the manual says 0, the unit's value is a run's
            self.assertEqual(sweep.reset_values(up, ep, rp), [(0x20000000, 32, 0x20, 'X0_REVID')])

    def test_mask_applies_reads_tsv(self):
        reads = ('start\tend\tcore\tclass\treason\n'
                 '20000010\t20000013\tboth\tmasked\ta serial number\n')
        with tempfile.TemporaryDirectory() as d:
            up = write(d, 'unit.tsv', self.UNIT)
            rp = write(d, 'reads.tsv', reads)
            out = os.path.join(d, 'out.tsv')
            sweep.mask_records(up, out, rp)
            with open(out) as f:
                text = f.read()
        self.assertNotIn('12345678', text)
        self.assertIn('20000010\t32\tr\tmasked\t-\t', text)
        self.assertIn('20000004\t32\tr\texc2e', text, 'faults are kept')
        self.assertIn('# masked reads.tsv ', text)

    def test_mask_of_a_mask_pass_keeps_the_writable_bits(self):
        reads = ('start\tend\tcore\tclass\treason\n'
                 '2006c400\t2006c4ff\tboth\tmasked\tmailbox RAM\n')
        unit = ('# hw-sweep 1\n# side unit\n# core master\n# pass mask-2\n'
                'addr\twidth\tstep\tresult\tvalue\tclass\n'
                '2006c400\t32\tsave\tok\t00004d2e\tpattern=0000ffff\n'
                '2006c400\t32\tones\tok\t0000ffff\t-\n'
                '2006c400\t32\tzeros\tok\t00000000\t-\n'
                '2006c400\t32\trestore\tok\t00004d2e\trestore=held\n'
                '2006c410\t32\tsave\tok\t000015ab\tpattern=0000000f,busy\n'
                '20063004\t32\tsave\tok\t00000000\tpattern=ffffffff\n')
        with tempfile.TemporaryDirectory() as d:
            up = write(d, 'unit.tsv', unit)
            rp = write(d, 'reads.tsv', reads)
            out = os.path.join(d, 'out.tsv')
            self.assertEqual(sweep.mask_records(up, out, rp), 3)
            with open(out) as f:
                text = f.read()
            facts = sweep.mask_facts(sweep.read_records(out)[1])
        self.assertNotIn('4d2e', text)
        self.assertNotIn('15ab', text)
        self.assertIn('2006c400\t32\tsave\tmasked\t-\tpattern=0000ffff,reason=masked\n', text)
        self.assertIn('2006c400\t32\tones\tok\t0000ffff\t-\n', text)
        self.assertIn('2006c400\t32\trestore\tmasked\t-\trestore=held,reason=masked\n', text)
        self.assertIn('2006c410\t32\tsave\tmasked\t-\tpattern=0000000f,busy,reason=masked\n', text)
        self.assertIn('20063004\t32\tsave\tok\t00000000\t', text, 'outside the range')
        self.assertEqual(facts[0x2006C400]['writable'], 0xFFFF)
        self.assertTrue(facts[0x2006C400]['restored'])
        self.assertNotIn('w1c', facts[0x2006C400], 'no candidates from a hidden value')

    def test_compact_runs_read_back_as_the_same_rows(self):
        unit = self.UNIT + ''.join('2000200%x\t32\tr\tok\t00000000\t-\n' % (4 * k)
                                   for k in range(4))
        with tempfile.TemporaryDirectory() as d:
            up = write(d, 'unit.tsv', unit)
            rp = write(d, 'reads.tsv', 'start\tend\tcore\tclass\treason\n')
            out = os.path.join(d, 'out.tsv')
            sweep.mask_records(up, out, rp, compact=True)
            with open(out) as f:
                text = f.read()
            self.assertIn('20000004-20000008\t32\tr\texc2e\t-\t-\n', text)
            self.assertIn('20002000-2000200c\t32\tr\tok\t00000000\t-\n', text)
            self.assertIn('20000010\t32\tr\tok\t12345678\t-\n', text, 'a lone row stays')
            self.assertEqual(sweep.read_records(out)[1], sweep.read_records(up)[1])
            again = os.path.join(d, 'again.tsv')
            sweep.mask_records(out, again, rp)
            self.assertEqual(sweep.read_records(again)[1], sweep.read_records(up)[1])

    def test_a_run_row_is_whole_words(self):
        for bad in ('20000002-2000000c', '20000010-20000000'):
            with self.assertRaises(ValueError):
                sweep.row_addrs(bad, 32)
        with self.assertRaises(ValueError):
            sweep.row_addrs('20000000-20000004', 16)


ENTRY = sweep.BASE
INFO = {'entry': ENTRY, 'sha': '0123456789abcdef'}
IMAGE = bytes(range(256)) * 5          # a stand-in routine: only its bytes are loaded
META = {'side': 'unit', 'core': 'master', 'point': 'p2-monitor', 'pass_': 'read'}


def small_blocks():
    """Four small blocks: plain words, one with a skipped word and halfwords, a single probe,
    core words."""
    return [('page 20001000', [(0x20001000 + 4 * k, 4, None, None) for k in range(16)]),
            ('page 20002000', [(0x20002000, 4, None, None), (0x20002004, 4, 'skip', None),
                               (0x20002008, 2, None, None), (0x2000200A, 2, None, None)]),
            ('probe 20100000', [(0x20100000, 4, None, None)]),
            ('core 1fc00000', [(0x1FC00000 + 4 * k, 4, None, None) for k in range(8)])]


class SessionCase(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.d = self.tmp.name
        self.said = []

    def tearDown(self):
        self.tmp.cleanup()

    def session(self, fake, blocks=None, name='s', **kw):
        blocks = blocks or small_blocks()
        return sweep.Session(sweep.ChannelLink(fake), IMAGE, INFO, sweep.plan_bytes(blocks),
                             blocks, os.path.join(self.d, name),
                             os.path.join(self.d, name + '.tsv'), META,
                             say=self.said.append, **kw)

    def stop(self, s, **kw):
        with self.assertRaises(sweep.Stop) as cm:
            s.run(**kw)
        return cm.exception

    def states(self, s):
        return {int(k): v for k, v in s.load_log()['state'].items()}

    def read(self, path):
        with open(path) as f:
            return f.read()


class SessionClean(SessionCase):
    def test_a_whole_pass_matches_the_decode_path(self):
        # the master's whole plan against the stand-in, then the existing decode path on the
        # same frames as a cdc.log: the two record files are the same bytes
        blocks = sweep.probes('master')
        fake = sweep.FakeMonitor()
        s = self.session(fake, blocks)
        out = s.run()
        self.assertEqual(out, os.path.join(self.d, 's.tsv'))
        self.assertTrue(all(v == 'done' for v in self.states(s).values()))
        self.assertEqual(len(self.states(s)), len(blocks))
        run_dir = os.path.join(self.d, 'run')
        os.makedirs(run_dir)
        fake.cdc_log(os.path.join(run_dir, 'cdc.log'))
        with contextlib.redirect_stdout(io.StringIO()):
            sweep.decode(run_dir, os.path.join(self.d, 'decoded.tsv'), blocks=blocks, meta=META)
        self.assertEqual(self.read(out), self.read(os.path.join(self.d, 'decoded.tsv')))
        # only PING, LAST, READ, LOAD and RUN went out: no WRITE, CALL or BUS
        self.assertEqual(set(fake.ops), {sweep.MON_PING, sweep.MON_LAST, sweep.MON_READ,
                                         sweep.MON_LOAD, sweep.MON_RUN})
        # one RUN per block, and READs between each RUN and the next
        kinds = [w.split()[0] for w, _ in s.sent]
        self.assertEqual(kinds.count('run'), len(blocks))
        runs = [k for k, w in enumerate(kinds) if w == 'run']
        self.assertTrue(all(kinds[a + 1] == 'read' for a in runs))

    def test_small_session_rows(self):
        fake = sweep.FakeMonitor(regs={0x20001000: 5, 0x20001004: 5, 0x20002008: 0x1234})
        s = self.session(fake)
        _, rows = sweep.read_records(s.run())
        self.assertEqual(rows[(0x20001000, 32, 'r')], ('ok', '00000005', []))
        self.assertEqual(rows[(0x20002004, 32, 'r')], ('skipped', '-', ['reason=skip']))
        self.assertEqual(rows[(0x20002008, 16, 'r')], ('ok', '1234', []))
        self.assertEqual(len(rows), 16 + 4 + 1 + 8)

    def test_the_results_area_is_emptied_before_it_would_overflow(self):
        blocks = small_blocks()
        regs = {0x20001000 + 4 * k: k + 1 for k in range(16)}      # 16 records
        whole = self.session(sweep.FakeMonitor(regs), blocks, 'whole').run()
        saved = sweep.RES_MAX
        sweep.RES_MAX = 20
        try:
            fake = sweep.FakeMonitor(regs)
            s = self.session(fake, blocks, 'small')
            out = s.run()
        finally:
            sweep.RES_MAX = saved
        self.assertEqual(self.read(out), self.read(whole))
        empties = [w for w, p in s.sent if w.startswith('run')
                   and struct.unpack('<I', p[5:9])[0] & sweep.ARG_EMPTY]
        self.assertGreater(len(empties), 1)


class SessionFailures(SessionCase):
    def test_no_answer_to_ping(self):
        e = self.stop(self.session(sweep.FakeMonitor(drop={1, 2, 3})))
        self.assertIn('did not answer ping', str(e))
        self.assertIn('3 tries', str(e))
        self.assertIn('power switch', str(e))

    def test_no_answer_while_reading_a_block_back(self):
        fake = sweep.FakeMonitor()
        s = self.session(fake)
        # requests: PING, LAST, two pre-flight READs, LOADs, then block 0's RUN and its READs
        loads = -(-len(IMAGE) // sweep.LOAD_CHUNK) - (-len(s.plan_data) // sweep.LOAD_CHUNK)
        run0 = 4 + loads + 1
        fake.drop = {run0 + 1, run0 + 2, run0 + 3}     # the results header's READ, 3 tries
        e = self.stop(s)
        self.assertIn('did not answer read', str(e))
        self.assertIn('3 tries', str(e))
        self.assertEqual(self.states(s), {0: 'failed'})
        self.assertEqual(fake.ops[run0 - 1:], [sweep.MON_RUN] + [sweep.MON_READ] * 3)
        retries = [e for e in s.load_log()['events'] if e[1] == 'retry']
        self.assertEqual([e[0] for e in retries], [0, 0])
        self.assertIn('READ 89f10000 x8: try 2 of 3', retries[0][2])
        # --resume: a monitor whose results area is empty (as after the power switch) shows
        # nothing to read back, so the block is run again
        s2 = self.session(sweep.FakeMonitor())
        self.assertTrue(s2.run(resume=True))
        self.assertEqual(set(self.states(s2).values()), {'done'})
        self.assertIn('run 0', [w for w, _ in s2.sent])

    def test_a_damaged_frame(self):
        fake = sweep.FakeMonitor(corrupt={1, 2, 3})
        e = self.stop(self.session(fake))
        self.assertIn('fails its check', str(e))

    def test_a_damaged_answer_to_run(self):
        fake = sweep.FakeMonitor()
        s = self.session(fake)
        loads = -(-len(IMAGE) // sweep.LOAD_CHUNK) - (-len(s.plan_data) // sweep.LOAD_CHUNK)
        fake.corrupt = {4 + loads + 1}
        e = self.stop(s)
        self.assertIn('block 0: the answer to its RUN came back damaged', str(e))
        self.assertEqual(self.states(s), {0: 'failed'})

    def test_a_block_that_hangs(self):
        s = self.session(sweep.FakeMonitor(hang=2))
        e = self.stop(s)
        self.assertEqual(e.code, 2)
        self.assertIn('BLOCK 2 DID NOT ANSWER', str(e))
        self.assertIn('probe 20100000, 20100000 to 20100003', str(e))
        self.assertIn('power switch', str(e))
        self.assertEqual(self.states(s), {0: 'done', 1: 'done', 2: 'hung'})
        self.assertEqual(sorted(s.stored_records()), [0, 1])
        self.assertFalse(os.path.exists(s.out), 'no record file until the pass is complete')

    def test_resume_after_a_hang(self):
        s = self.session(sweep.FakeMonitor(hang=2))
        self.stop(s)
        # the power switch: the DDR is gone, the note on the drive is not
        note = (0x52554E31, ENTRY, 2)
        fake = sweep.FakeMonitor(note=note)
        s2 = self.session(fake)
        out = s2.run(resume=True)
        self.assertEqual(self.states(s2), {0: 'done', 1: 'done', 2: 'hung', 3: 'done'})
        runs = [struct.unpack('<I', p[5:9])[0] & 0xFFFF for w, p in s2.sent if w.startswith('run')]
        self.assertEqual(runs, [3])
        self.assertIn([sweep.MON_LAST, 0], [list(p) for w, p in s2.sent if w == 'last'])
        self.assertTrue(any('never returned' in x and 'block 2' in x for x in self.said))
        _, rows = sweep.read_records(out)
        self.assertEqual(rows[(0x20100000, 32, 'r')][0], 'hang')
        self.assertEqual(rows[(0x1FC00000, 32, 'r')][0], 'ok')

    def test_a_block_left_running_is_hung_only_if_the_note_says_so(self):
        s = self.session(sweep.FakeMonitor())
        s.open_log()
        s.mark(0, 'running', 'test')
        s2 = self.session(sweep.FakeMonitor())                  # no note: it returned
        s2.run(resume=True)
        self.assertEqual(self.states(s2)[0], 'done')
        s3 = self.session(sweep.FakeMonitor(), name='t')
        s3.run(first_only=True)
        s3.log['next'] = 1
        s3.mark(1, 'running', 'test')
        s4 = self.session(sweep.FakeMonitor(note=(0x52554E31, ENTRY, 1)), name='t')
        self.assertTrue(s4.run(resume=True))
        self.assertEqual(self.states(s4)[1], 'hung')

    def test_skip_hung(self):
        s = self.session(sweep.FakeMonitor(hang=1))
        self.stop(s)
        fake = sweep.FakeMonitor()
        s2 = self.session(fake)
        out = s2.run(skip_hung=True)
        self.assertTrue(os.path.exists(os.path.join(s2.sdir, 'session-1.json')))
        self.assertTrue(os.path.exists(os.path.join(s2.sdir, 'records-1.tsv')))
        self.assertEqual(self.states(s2), {0: 'done', 1: 'hung', 2: 'done', 3: 'done'})
        runs = [struct.unpack('<I', p[5:9])[0] & 0xFFFF for w, p in s2.sent if w.startswith('run')]
        self.assertEqual(runs, [0, 2, 3])
        _, rows = sweep.read_records(out)
        self.assertEqual(rows[(0x20002000, 32, 'r')][0], 'hang')

    def test_an_existing_session_is_not_started_over(self):
        s = self.session(sweep.FakeMonitor(hang=1))
        self.stop(s)
        fake = sweep.FakeMonitor()
        e = self.stop(self.session(fake))
        self.assertIn('--resume', str(e))
        self.assertIn('hung: 1', str(e))
        self.assertEqual(fake.ops, [], 'nothing sent')

    def test_another_plan_is_refused(self):
        s = self.session(sweep.FakeMonitor())
        s.run()
        other = small_blocks()[:3]
        e = self.stop(self.session(sweep.FakeMonitor(), other), resume=True)
        self.assertIn('another routine or plan', str(e))

    def test_preflight_refuses_an_armed_fault_reset(self):
        fake = sweep.FakeMonitor(fault_reset=True)
        s = self.session(fake)
        e = self.stop(s)
        self.assertIn('the SEC would reset the unit', str(e))
        self.assertNotIn(sweep.MON_LOAD, fake.ops)
        self.assertNotIn(sweep.MON_RUN, fake.ops)

    def test_the_override_goes_on_and_the_routine_refuses(self):
        fake = sweep.FakeMonitor(fault_reset=True)
        s = self.session(fake, allow_fault_reset=True)
        e = self.stop(s)
        self.assertIn('routine returned 80000003', str(e))
        self.assertIn(sweep.MON_RUN, fake.ops)
        self.assertEqual(self.states(s), {0: 'failed'})

    def test_the_guard(self):
        s = self.session(sweep.FakeMonitor())
        bad = [bytes([2]) + struct.pack('<II', 0x20043068, 1),                 # WRITE
               bytes([4]) + struct.pack('<II', ENTRY, 0),                       # CALL
               bytes([6, 0]),                                                   # BUS
               bytes([sweep.MON_LOAD]) + struct.pack('<I', sweep.RES_ADDR) + b'x',
               bytes([sweep.MON_LOAD]) + struct.pack('<I', 0x89E00000) + b'x',
               bytes([sweep.MON_READ]) + struct.pack('<IB', 0x20043068, 1),
               bytes([sweep.MON_RUN]) + struct.pack('<III', ENTRY + 4, 0, sweep.RUN_MS),
               bytes([sweep.MON_LAST, 1])]
        for p in bad:
            with self.assertRaises(sweep.Stop, msg=p.hex()):
                s.guard(p)
        s.guard(bytes([sweep.MON_READ]) + struct.pack('<IB', sweep.SEC_FCTL, 1))
        s.guard(bytes([sweep.MON_LOAD]) + struct.pack('<I', sweep.PLAN_ADDR) + b'x')

    def test_first_block_only(self):
        whole = self.session(sweep.FakeMonitor(), name='whole').run()
        s = self.session(sweep.FakeMonitor())
        self.assertIsNone(s.run(first_only=True))
        self.assertEqual(self.states(s), {0: 'done'})
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            sweep.first_block_report(s, s.blocks, whole)
        self.assertIn('0 rows differ', out.getvalue())
        self.assertIn('--resume', out.getvalue())
        self.assertEqual(len(self.read(os.path.join(s.sdir, 'block-0.txt')).splitlines()), 17)
        s2 = self.session(sweep.FakeMonitor())
        self.assertEqual(self.read(s2.run(resume=True)), self.read(whole))


class SessionRetries(SessionCase):
    """Requests safe to send again are tried again; the stream stays in step."""

    def run0(self, s):
        loads = -(-len(IMAGE) // sweep.LOAD_CHUNK) - (-len(s.plan_data) // sweep.LOAD_CHUNK)
        return 4 + loads + 1                    # block 0's RUN, as a request number

    def clean(self):
        return self.read(self.session(sweep.FakeMonitor(), name='clean').run())

    def test_a_dropped_read_is_tried_again(self):
        fake = sweep.FakeMonitor()
        s = self.session(fake)
        run0 = self.run0(s)
        fake.drop = {run0 + 1}
        out = s.run()
        self.assertEqual(self.read(out), self.clean())
        self.assertEqual(fake.ops[run0 - 1:run0 + 4],
                         [sweep.MON_RUN, sweep.MON_READ, sweep.MON_READ, sweep.MON_PING,
                          sweep.MON_READ])
        ev = [e for e in s.load_log()['events'] if e[1] == 'retry']
        self.assertEqual(len(ev), 2)
        self.assertIn('try 2 of 3', ev[0][2])
        self.assertEqual(ev[1][0], 0)
        self.assertIn('block   0 page 20001000                2 records (1 request repeated)',
                      self.said)

    def test_a_damaged_frame_on_read_is_tried_again(self):
        fake = sweep.FakeMonitor()
        s = self.session(fake)
        fake.corrupt = {self.run0(s) + 2}       # the first READ of the records
        out = s.run()
        self.assertEqual(self.read(out), self.clean())
        self.assertTrue(any('fails its check' in e[2] for e in s.load_log()['events']
                            if e[1] == 'retry'))

    def test_a_late_reply_does_not_put_the_stream_out_of_step(self):
        fake = sweep.FakeMonitor()
        s = self.session(fake)
        run0 = self.run0(s)
        # the header READ's reply comes only once its retry has gone out, before the retry's
        fake.late = {run0 + 1}
        out = s.run()
        self.assertEqual(self.read(out), self.clean())
        ev = [e[2] for e in s.load_log()['events'] if e[1] == 'retry']
        self.assertIn('1 late copies thrown away', ev[-1])

    def test_a_late_ping_reply_is_checked_with_last(self):
        fake = sweep.FakeMonitor(late={1})
        s = self.session(fake)
        out = s.run()
        self.assertEqual(self.read(out), self.clean())
        self.assertEqual(fake.ops[:4], [sweep.MON_PING, sweep.MON_PING, sweep.MON_LAST,
                                        sweep.MON_LAST])

    def test_a_run_without_reply_is_not_tried_again(self):
        fake = sweep.FakeMonitor()
        s = self.session(fake)
        run0 = self.run0(s)
        fake.drop = {run0}
        e = self.stop(s)
        self.assertEqual(e.code, 2)
        self.assertIn('BLOCK 0 DID NOT ANSWER', str(e))
        self.assertEqual(fake.ops.count(sweep.MON_RUN), 1)
        self.assertEqual(self.states(s), {0: 'hung'})

    def test_resume_reads_back_a_block_whose_run_was_answered(self):
        fake = sweep.FakeMonitor()
        s = self.session(fake)
        s.run(first_only=True)
        run1 = len(fake.ops) + 4 + 1            # PING, LAST, two pre-flight READs, then RUN
        loads = -(-len(IMAGE) // sweep.LOAD_CHUNK) - (-len(s.plan_data) // sweep.LOAD_CHUNK)
        run1 += loads
        fake.drop = {run1 + 1, run1 + 2, run1 + 3}
        s1 = self.session(fake)
        self.stop(s1, resume=True)
        self.assertEqual(self.states(s1), {0: 'done', 1: 'failed'})
        # the same unit, still up: --resume reads block 1 back instead of running it again
        fake.drop = set()
        s2 = self.session(fake)
        out = s2.run(resume=True)
        runs = [struct.unpack('<I', p[5:9])[0] & 0xFFFF for w, p in s2.sent if w.startswith('run')]
        self.assertEqual(runs, [2, 3])
        self.assertEqual(self.read(out), self.clean())
        self.assertTrue(any('read back' in x and x.startswith('block   1') for x in self.said))
        self.assertEqual(self.states(s2), {0: 'done', 1: 'done', 2: 'done', 3: 'done'})

    def test_resume_runs_again_when_the_area_holds_another_block(self):
        fake = sweep.FakeMonitor()
        s = self.session(fake)
        s.run(first_only=True)
        n = len(fake.ops) + 4 + 1 - (-len(IMAGE) // sweep.LOAD_CHUNK) \
            - (-len(s.plan_data) // sweep.LOAD_CHUNK)
        fake.drop = {n + 1, n + 2, n + 3}
        self.stop(self.session(fake), resume=True)
        fake.drop = set()
        fake.routine(sweep.ARG_EMPTY | 3)       # something else ran since
        s2 = self.session(fake)
        s2.run(resume=True)
        runs = [struct.unpack('<I', p[5:9])[0] & 0xFFFF for w, p in s2.sent if w.startswith('run')]
        self.assertEqual(runs, [1, 2, 3])

    def test_the_real_sessions_log_shape(self):
        # a log like the first unit session's: block 1 failed before the RUN's value was logged
        s = self.session(sweep.FakeMonitor())
        s.open_log()
        s.log['events'] = [[0, 'running', 'RUN %08x(00020000)' % ENTRY], [0, 'done', '9 records'],
                           [1, 'running', 'RUN %08x(00000001)' % ENTRY],
                           [1, 'failed', sweep.NOT_READ_BACK + ': the monitor did not answer '
                            'read (no reply within 3.0 s): ...']]
        s.log['state'] = {'0': 'done', '1': 'failed'}
        self.assertEqual(s.read_back_candidate(), (1, 9, None))
        s.log['events'][-1][2] = 'the answer to RUN was damaged (x)'
        self.assertIsNone(s.read_back_candidate())


class ReadPassUnchanged(unittest.TestCase):
    def test_the_read_plan_is_the_fixtures(self):
        # the fixture's header names this plan; the other passes must not change it
        data = sweep.plan_bytes(sweep.probes('master'))
        self.assertEqual(sweep.hashlib.sha256(data).hexdigest()[:16], 'bca0d108668b0df8')

    def test_a_read_session_refuses_the_other_passes_bits(self):
        s = sweep.Session(sweep.ChannelLink(sweep.FakeMonitor()), IMAGE, INFO,
                          sweep.plan_bytes(small_blocks()), small_blocks(), '/nonexistent',
                          '/nonexistent.tsv', META)
        for bit in (sweep.ARG_CLEAR, sweep.ARG_ARMED):
            with self.assertRaises(sweep.Stop):
                s.guard(bytes([sweep.MON_RUN]) + struct.pack('<III', ENTRY, 1 | bit,
                                                             sweep.RUN_MS))
        s.guard(bytes([sweep.MON_RUN]) + struct.pack('<III', ENTRY, 1 | sweep.ARG_EMPTY,
                                                     sweep.RUN_MS))


class Dense(unittest.TestCase):
    REGS = [(0x20004000, 32, 'SEC0', 'SEC0_GCTL'), (0x20010000, 32, 'X', 'X_A')]
    READS = ('start\tend\tcore\tclass\treason\n'
             '20030000\t20030fff\tboth\tskip\ta FIFO\n')

    def test_pages_whose_one_word_read_a_value_nearest_first(self):
        rows = ''.join('%08x\t32\tr\t%s\t%s\t-\n' % (p, r, v) for p, r, v in (
            (0x20005000, 'ok', '00000001'), (0x20020000, 'ok', '00000000'),
            (0x20031000, 'ok', '00000000'), (0x20006000, 'exc2e', '-'),
            (0x20011000, 'ok', '00000000')))
        with tempfile.TemporaryDirectory() as d:
            rec = write(d, 'unit.tsv', HEAD % 'unit' + rows)
            reads = write(d, 'reads.tsv', self.READS)
            pages = sweep.dense_pages('master', rec, self.REGS, reads)
            # 20005000 and 20011000 are next to a page read whole; 20020000 is 16 pages from
            # one; 20031000 is next to a skipped page: last. 20006000 faulted: not read.
            self.assertEqual(pages, [0x20005000, 0x20011000, 0x20020000, 0x20031000])
            blocks = sweep.dense_probes('master', rec, self.REGS, reads)
        self.assertEqual([b[0] for b in blocks][0], 'dense 20005000')
        self.assertEqual([(a, n) for a, n, _, _ in blocks[0][1][:2]],
                         [(0x20005000, 4), (0x20005004, 4)])
        self.assertTrue(all(len(lst) == 1024 for _, lst in blocks))

    def test_the_fixtures_dense_plan(self):
        blocks = sweep.dense_probes('master')
        self.assertEqual(len(blocks), 250)
        names = [b[0] for b in blocks]
        for p in (0x20007000, 0x2001B000, 0x200F1000, 0x200FF000, 0x20200000, 0x1FC05000,
                  0x1FC09000):
            self.assertIn('dense %08x' % p, names)
        # the pages beside the crypto engines and the core trace page come last; their values
        # are masked
        tail = names[-12:]
        self.assertIn('dense 200f1000', tail)
        self.assertIn('dense 1fc05000', tail)
        by = dict(blocks)
        self.assertEqual({c for _, _, c, _ in by['dense 200f2000']}, {'masked'})
        # page 20007000: plain reads but the words reads.tsv masks after the unit's pass
        self.assertEqual({(a, c) for a, _, c, _ in by['dense 20007000'] if c},
                         {(0x20007100 + 4 * k, 'masked') for k in range(9)})
        data = sweep.plan_bytes(blocks)
        self.assertNotEqual(sweep.hashlib.sha256(data).hexdigest()[:16], 'bca0d108668b0df8')

    def test_a_dense_session(self):
        blocks = [('dense 20010000', [(0x20010000 + 4 * k, 4, None, None) for k in range(1024)]),
                  ('dense 200f1000', [(0x200F1000 + 4 * k, 4, 'masked', {'reason': 'x'})
                                      for k in range(1024)])]
        with tempfile.TemporaryDirectory() as d:
            meta = dict(META, pass_='dense', plan='dense 0123456789abcdef')
            s = sweep.Session(sweep.ChannelLink(sweep.FakeMonitor()), IMAGE, INFO,
                              sweep.plan_bytes(blocks), blocks, os.path.join(d, 's'),
                              os.path.join(d, 's.tsv'), meta, say=lambda *x: None,
                              pass_='dense')
            hdr, rows = sweep.read_records(s.run())
            self.assertEqual(s.load_log()['pass'], 'dense')
        self.assertEqual((hdr['pass'], hdr['plan']), ('dense', 'dense 0123456789abcdef'))
        self.assertEqual(len(rows), 2048)
        self.assertEqual(rows[(0x200F1004, 32, 'r')], ('masked', '-', ['reason=masked']))
        runs = [w for w, _ in s.sent if w.startswith('run')]
        self.assertEqual(len(runs), 2, 'one page a RUN')


def status_fake(**kw):
    """A stand-in whose refused reads set what the unit showed after the read pass: the core's
    DSTAT and fault address, and TRU0's address error for a TRU hole."""
    def left(fake, addr):
        fake.regs[sweep.DSTAT_ADDR] = 0x00020000
        fake.regs[sweep.FADDR_ADDR] = addr
        if addr & ~0xFFF == 0x20001000 and not fake.regs.get(0x200017EC, 0) & 2:
            fake.regs[0x200017E8] = addr & 0xFFF
            fake.regs[0x200017EC] = fake.regs.get(0x200017EC, 0) | 2
    faults = {a: 0x2E for _, a, _ in sweep.STATUS_CASES if a != 0x20043068}
    regs = {a: 0 for a, _, _ in sweep.STATUS_SET if a}
    return sweep.FakeMonitor(regs=regs, faults=faults, on_fault=left, w1c={0x200017EC: 3},
                             **kw)


class FaultStatus(SessionCase):
    def run_status(self, fake, clear=False, flags=None):
        blocks, data = sweep.status_plan(clear)
        flags = (sweep.ARG_CLEAR if clear else 0) if flags is None else flags
        s = sweep.Session(sweep.ChannelLink(fake), IMAGE, INFO, data, blocks,
                          os.path.join(self.d, 's'), os.path.join(self.d, 's.tsv'),
                          dict(META, pass_='fault-status'), say=self.said.append,
                          pass_='fault-status', rows=sweep.status_rows, flags=flags)
        return s, sweep.read_records(s.run())[1]

    def test_before_and_after_each_refused_read(self):
        fake = status_fake()
        s, rows = self.run_status(fake)
        self.assertEqual(fake.writes, [], 'nothing written')
        n = len(sweep.STATUS_CASES)
        self.assertEqual(len(rows), n * (2 * len(sweep.STATUS_SET) + 3))
        # the control reads, and its handler saw nothing
        self.assertEqual(rows[(0x20043068, 32, 'c0-read')][0], 'ok')
        self.assertEqual(rows[(sweep.DSTAT_ADDR, 32, 'c0-handler')][0], 'noexc')
        # the first refused read: DSTAT 0 before, the fault after (it stays: the next case's
        # before holds it)
        self.assertEqual(rows[(sweep.DSTAT_ADDR, 32, 'c1-before')][1], '00000000')
        self.assertEqual(rows[(sweep.DSTAT_ADDR, 32, 'c1-after')][1], '00020000')
        self.assertEqual(rows[(sweep.DSTAT_ADDR, 32, 'c2-before')][1], '00020000')
        # the empty page: the handler saw its address
        self.assertEqual(rows[(0x20009000, 32, 'c3-read')],
                         ('exc2e', '-', ['name=empty-page', 'seqstat=0000002e']))
        self.assertEqual(rows[(sweep.DSTAT_ADDR, 32, 'c3-after')][1], '00020000')
        self.assertEqual(rows[(sweep.FADDR_ADDR, 32, 'c3-handler')][1], '20009000')
        self.assertEqual(rows[(0, 32, 'c3-after')][1], '0000002e')         # SEQSTAT
        # TRU0: clean before its own case, its address error after
        last = 'c%d' % (n - 1)
        self.assertEqual(rows[(0x200017EC, 32, last + '-before')][1], '00000000')
        self.assertEqual(rows[(0x200017EC, 32, last + '-after')][1], '00000002')
        self.assertEqual(rows[(0x200017E8, 32, last + '-after')][1], '000001a0')

    def test_the_clear_writes_only_its_list_and_only_when_asked(self):
        fake = status_fake()
        s, rows = self.run_status(fake, clear=True)
        want = [(a, v) for a, v, _, _ in sweep.STATUS_CLEAR] * len(sweep.STATUS_CASES)
        self.assertEqual(fake.writes, want)
        self.assertEqual(rows[(0x200017EC, 32, 'c0-clear')],
                         ('cleared', '00000003', ['name=TRU0_STAT']))
        # without --clear-status the session refuses to send the clear bit
        s = sweep.Session(sweep.ChannelLink(status_fake()), IMAGE, INFO, b'', [], self.d,
                          self.d + '.tsv', META, pass_='fault-status', flags=0)
        with self.assertRaises(sweep.Stop):
            s.guard(bytes([sweep.MON_RUN]) + struct.pack('<III', ENTRY, sweep.ARG_CLEAR,
                                                         sweep.RUN_MS))

    def test_the_cases_and_the_set_are_what_the_unit_showed(self):
        _, unit = sweep.read_records(sweep.FIXTURE)
        for name, a, _ in sweep.STATUS_CASES:
            self.assertEqual(unit[(a, 32, 'r')][0], 'ok' if name == 'control' else 'exc2e', name)
        for a, name, _ in sweep.STATUS_SET:
            if a:
                self.assertEqual(unit[(a, 32, 'r')][0], 'ok', name)
        for a, _, name, _ in sweep.STATUS_CLEAR:
            self.assertTrue(sweep.check_writes([(a, 4)], 'master'), '%s is denied in '
                            'writes.tsv: the clear is its own opt-in' % name)


def mask_blocks(regs):
    return sweep.mask_plan([(a, 'R%x' % a, inst, pat, keep) for a, inst, pat, keep in regs])


class MaskPass(SessionCase):
    A, B, C, D = 0x2007C004, 0x2007C00C, 0x2007C008, 0x2007D004

    def session(self, fake, regs, flags=sweep.ARG_ARMED, name='m'):
        blocks, data = mask_blocks(regs)
        return sweep.Session(sweep.ChannelLink(fake), IMAGE, INFO, data, blocks,
                             os.path.join(self.d, name), os.path.join(self.d, name + '.tsv'),
                             dict(META, pass_='mask'), say=self.said.append, pass_='mask',
                             rows=sweep.mask_rows, flags=flags)

    def allow(self, *addrs):
        return [(a, 'R', 'X', 0xFFFFFFFF & ~k, k) for a, k in addrs]

    def test_the_tier_1_list(self):
        regs = sweep.mask_registers()
        insts = {i for _, _, i, _, _ in regs}
        self.assertEqual(insts, {'TIMER0', 'DMA0', 'DMA1', 'DMA2', 'DMA3', 'DMA14', 'DMA15'})
        self.assertFalse([a for a, _, _, _, _ in regs if 0x20082000 <= a < 0x20084000],
                         "DMA6 and DMA7 are SPI1's channels: no sweep writes on an SPI")
        self.assertFalse([a for a, _, _, _, _ in regs if 0x200B0000 <= a < 0x200B2000],
                         'CRC0 and CRC1 are out of tier 1')
        self.assertEqual(sweep.check_writes([(a, 4) for a, _, _, _, _ in regs], 'master'), [])
        cfg = {a: (p, k) for a, n, _, p, k in regs if n.endswith('_CFG') and n.startswith('DMA')}
        self.assertEqual(len(cfg), 6)
        self.assertTrue(all(v == (0xFFFFFFFE, 1) for v in cfg.values()))

    def test_storage_read_only_bits_and_the_facts(self):
        regs = [(self.A, 'DMA0', 0xFFFFFFFF, 0), (self.B, 'DMA0', 0xFFFFFFFF, 0),
                (self.C, 'DMA0', 0xFFFFFFFE, 1)]
        fake = sweep.FakeMonitor(regs={self.A: 0x1234, self.B: 0x10, self.C: 0},
                                 ro={self.B: 0xFFFF0000},
                                 allow=self.allow((self.A, 0), (self.B, 0), (self.C, 1)))
        out = self.session(fake, regs).run()
        _, rows = sweep.read_records(out)
        self.assertEqual(rows[(self.A, 32, 'save')], ('ok', '00001234', ['pattern=ffffffff']))
        self.assertEqual(rows[(self.A, 32, 'ones')][1], 'ffffffff')
        self.assertEqual(rows[(self.A, 32, 'restore')], ('ok', '00001234', ['restore=held']))
        self.assertEqual(fake.regs[self.A], 0x1234, 'restored')
        facts = sweep.mask_facts(rows)
        self.assertEqual(facts[self.A]['writable'], 0xFFFFFFFF)
        self.assertEqual(facts[self.B]['writable'], 0x0000FFFF)
        self.assertEqual(facts[self.B]['ones_differ'], 0xFFFF0000)
        self.assertEqual(facts[self.C]['pattern'], 0xFFFFFFFE)
        self.assertTrue(all(f['restored'] for f in facts.values()))
        self.assertIn('restore held', sweep.mask_facts_text(out))
        # the writes: ones, zeros, the saved value; the enable bit never written as 1
        self.assertEqual([v for a, v in fake.writes if a == self.C], [0xFFFFFFFE, 0, 0])

    def test_restore_on_an_exception_during_the_write(self):
        regs = [(self.A, 'DMA0', 0xFFFFFFFF, 0)]
        fake = sweep.FakeMonitor(regs={self.A: 0x55}, wfault_once={self.A: 0x2E},
                                 allow=self.allow((self.A, 0)))
        _, rows = sweep.read_records(self.session(fake, regs).run())
        self.assertEqual(rows[(self.A, 32, 'ones')], ('exc2e', '-', ['at=write']))
        self.assertEqual(rows[(self.A, 32, 'zeros')][0], 'skipped')
        self.assertEqual(rows[(self.A, 32, 'restore')], ('ok', '00000055', ['restore=held']))
        self.assertEqual(fake.writes, [(self.A, 0x55)], 'only the restore went through')

    def test_a_failed_restore_stops_the_block_and_the_session(self):
        # a write-1-to-clear bit set before: the restore cannot set it again
        regs = [(self.A, 'DMA0', 0xFFFFFFFF, 0), (self.B, 'DMA0', 0xFFFFFFFF, 0),
                (self.C, 'DMA0', 0xFFFFFFFE, 1), (self.D, 'DMA1', 0xFFFFFFFF, 0)]
        fake = sweep.FakeMonitor(regs={self.A: 0, self.B: 0x1}, w1c={self.B: 0x1},
                                 allow=self.allow((self.A, 0), (self.B, 0), (self.C, 1),
                                                  (self.D, 0)))
        s = self.session(fake, regs)
        e = self.stop(s)
        self.assertEqual(e.code, 3)
        self.assertIn('A RESTORE FAILED', str(e))
        self.assertIn('2007c00c: saved 00000001', str(e))
        self.assertIn('power switch', str(e))
        self.assertEqual(self.states(s), {0: 'restore-failed'})
        self.assertNotIn(self.C, [a for a, _ in fake.writes], 'nothing after it in the block')
        self.assertEqual(fake.ops.count(sweep.MON_RUN), 1, 'no further block')
        self.assertIn(0, s.stored_records(), 'its records are kept')
        e = self.stop(self.session(fake, regs), resume=True)
        self.assertIn('restore failed in block 0', str(e))

    def test_a_write_that_always_faults_fails_its_restore(self):
        regs = [(self.A, 'DMA0', 0xFFFFFFFF, 0)]
        fake = sweep.FakeMonitor(regs={self.A: 7}, wfaults={self.A: 0x2E},
                                 allow=self.allow((self.A, 0)))
        e = self.stop(self.session(fake, regs))
        self.assertIn('restore write', str(e))

    def test_the_routine_refuses_what_is_not_on_its_list(self):
        # the plan asks for an address the routine's own list lacks, and a pattern that sets a
        # kept-clear bit: the routine writes neither (the stand-in models passes.S; the real
        # routine is checked by test_the_mask_routine_in_emu_xy)
        regs = [(0x20004010, 'SEC0', 0xFFFFFFFF, 0), (self.C, 'DMA0', 0xFFFFFFFF, 0)]
        fake = sweep.FakeMonitor(allow=self.allow((self.C, 1)))
        _, rows = sweep.read_records(self.session(fake, regs).run())
        self.assertEqual(rows[(0x20004010, 32, 'save')][0], 'refused')
        self.assertIn('reason=not on the routine\'s allow list', rows[(0x20004010, 32, 'save')][2])
        self.assertIn('reason=the pattern sets a kept-clear bit', rows[(self.C, 32, 'save')][2])
        self.assertEqual(fake.writes, [])

    def test_unarmed_the_routine_writes_nothing(self):
        regs = [(self.A, 'DMA0', 0xFFFFFFFF, 0)]
        fake = sweep.FakeMonitor(allow=self.allow((self.A, 0)))
        s = self.session(fake, regs, flags=0)
        e = self.stop(s)
        self.assertIn('not armed', str(e))
        self.assertEqual(fake.writes, [])

    def test_the_guard_allows_only_the_armed_bit(self):
        s = self.session(sweep.FakeMonitor(), [(self.A, 'DMA0', 0xFFFFFFFF, 0)])
        s.guard(bytes([sweep.MON_RUN]) + struct.pack('<III', ENTRY, sweep.ARG_ARMED,
                                                     sweep.RUN_MS))
        for bad in (bytes([sweep.MON_RUN]) + struct.pack('<III', ENTRY, sweep.ARG_CLEAR,
                                                         sweep.RUN_MS),
                    bytes([2]) + struct.pack('<II', self.A, 1)):              # WRITE
            with self.assertRaises(sweep.Stop):
                s.guard(bad)

    def unit_args(self, **kw):
        a = dict(session=os.path.join(self.d, 'u'), out=None, bootloader=None, testos=None,
                 unit_label=None, dry_run=False, watch_hwerr=False, allow_fault_reset=False,
                 first_block_only=False, port=None, resume=False, skip_hung=False,
                 emu_records=None, pass_='mask', records=None, clear_status=False,
                 owners_go=None)
        a.update(kw)
        return argparse.Namespace(**a)

    def with_fake_build(self, fn):
        def refuse(*a, **k):
            raise AssertionError('a device was opened')
        allow = sweep.mask_registers()
        blocks, data = sweep.mask_plan(allow)
        spec = dict(name='mask', info=INFO, image=IMAGE, blocks=blocks, plan=data,
                    rows=sweep.mask_rows, flags=sweep.ARG_ARMED, plan_hash='0' * 16,
                    allow=allow, clear=False)
        saved = sweep.UnitLink, sweep.testos_mon, sweep.pass_spec
        sweep.UnitLink = sweep.testos_mon = refuse
        sweep.pass_spec = lambda *a, **k: spec
        out, err = io.StringIO(), io.StringIO()
        try:
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = fn()
        finally:
            sweep.UnitLink, sweep.testos_mon, sweep.pass_spec = saved
        return code, out.getvalue(), err.getvalue(), allow

    def test_the_mask_pass_will_not_start_without_the_owners_go(self):
        for go in (None, '2'):
            code, out, err, allow = self.with_fake_build(
                lambda: sweep.unit(self.unit_args(owners_go=go)))
            self.assertEqual(code, 2)
            self.assertIn(sweep.OWNERS_GO, err)
            self.assertIn('nothing was opened', err)
            # every register it would write is listed first
            for a, _, _, _, _ in allow:
                self.assertIn('%08x' % a, out)

    def test_the_mask_dry_run_lists_and_frames_and_opens_nothing(self):
        code, out, _, allow = self.with_fake_build(
            lambda: sweep.unit(self.unit_args(dry_run=True)))
        self.assertEqual(code, 0)
        self.assertIn('WRITES each of these %d registers' % len(allow), out)
        self.assertIn('no device was opened', out)
        runs = [x for x in out.splitlines() if x[:5].strip().isdigit() and ' run ' in x]
        self.assertEqual(len(runs), 7)

    @unittest.skipUnless(os.environ.get('BFIN_GNU_BIN') and os.environ.get('EMU_XY'),
                         'needs BFIN_GNU_BIN and EMU_XY')
    def test_the_mask_routine_in_emu_xy(self):
        # the real routine, built with the real list, under `emu-xy cost call`: unarmed it
        # writes nothing; armed it refuses a RAM word and SEC0_FCTL itself
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertTrue(sweep.selftest_mask(), out.getvalue())

    @unittest.skipUnless(os.environ.get('BFIN_GNU_BIN') and os.environ.get('EMU_XY'),
                         'needs BFIN_GNU_BIN and EMU_XY')
    def test_the_status_routine_in_emu_xy(self):
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertTrue(sweep.selftest_status(), out.getvalue())


class MaskTier2(SessionCase):
    """Tier 2 of the mask pass: its own list, plan, session and record file (pass mask-2)."""

    def regs(self):
        return sweep.mask_registers(tier='2')

    def test_the_tier_2_list(self):
        regs = self.regs()
        by = {a: (n, i, p, k) for a, n, i, p, k in regs}
        self.assertEqual({i for _, i, _, _ in by.values()},
                         {'TIMER0', 'SPORT0', 'EPPI0', 'CAN0', 'CAN1', 'CNT0', 'HADC0'})
        self.assertEqual(len(regs), 119)
        self.assertEqual(sweep.check_writes([(a, 4) for a in by], 'master'), [])
        for a in by:
            # nothing belonging to an SPI (SPI0-2, SPIHP0), no DMA channel, no flash window
            self.assertFalse(0x20055000 <= a < 0x20059000, '%08x is an SPI\'s' % a)
            self.assertFalse(0x2007C000 <= a < 0x200A4000, '%08x is a DMA channel' % a)
            self.assertFalse(0x40000000 <= a < 0x50000000)
        left_out = {0x20043004: 'TIMER0_RUN', 0x20043008: 'RUN_SET', 0x2004300C: 'RUN_CLR',
                    0x20043014: 'STOP_CFG_SET', 0x20043018: 'STOP_CFG_CLR',
                    0x20043028: 'TRG_IE', 0x2007000C: 'CNT0_CMD', 0x20070014: 'CNT0_CNTR',
                    0x20074000: 'HADC0_CTL', 0x20074010: 'HADC0_DATA0',
                    0x2004D040: 'SPORT0_TXPRI_A', 0x2004D048: 'SPORT0_TXSEC_A',
                    0x2004D0C0: 'SPORT0_TXPRI_B', 0x2004D0C8: 'SPORT0_TXSEC_B',
                    0x2006C200: 'CAN0_MC1', 0x2006C208: 'CAN0_TRS1', 0x2006C2A0: 'CAN0_CTL',
                    0x2006D2A0: 'CAN1_CTL', 0x2006C300: 'CAN0_AM00L', 0x2006C460: 'CAN0 MB3'}
        for a, what in left_out.items():
            self.assertNotIn(a, by, what)
        # no CAN control register, acceptance mask or mailbox but 0, 1, 30 and 31
        for a, (n, i, _, _) in by.items():
            if i.startswith('CAN'):
                self.assertIn((a & 0xFFF) // 0x20, (0x20, 0x21, 0x3E, 0x3F), '%08x %s' % (a, n))
        keeps = {'SPORT0_CTL_A': 0x03004401, 'SPORT0_CTL_B': 0x03004401, 'SPORT0_MCTL_A': 1,
                 'SPORT0_MCTL_B': 1, 'EPPI0_CTL': 0x603, 'CNT0_CFG': 1}
        for a, (n, i, p, k) in by.items():
            self.assertEqual(p & k, 0, 'the ones word never sets a kept-clear bit')
            self.assertEqual(p, 0xFFFFFFFF & ~k)
            if n in keeps:
                self.assertEqual(k, keeps[n], n)
            elif n.endswith('_LENGTH'):
                self.assertEqual(k, 0xFFFFFFF0, n)
            elif i.startswith('CAN'):
                self.assertEqual(k, 0xFFFF0000, n)
            else:
                self.assertEqual(k, 0, n)
        # enables kept clear: SPORT SPENPRI/SPENSEC, EPPI EN, CNT EN, MCE
        self.assertTrue(by[0x2004D000][3] & 0x01000001 == 0x01000001)
        self.assertTrue(by[0x20063020][3] & 1 and by[0x20070000][3] & 1)

    def test_tier_1_is_unchanged_and_apart(self):
        t1 = sweep.mask_registers()
        _, data = sweep.mask_plan(t1)
        self.assertEqual(hashlib.sha256(data).hexdigest()[:16], 'e791970871329890')
        self.assertFalse({a for a, *_ in t1} & {a for a, *_ in self.regs()})

    def test_the_pass_names(self):
        self.assertEqual(sweep.mask_pass_of('mask', None, None), 'mask')
        self.assertEqual(sweep.mask_pass_of('mask', '2', None), 'mask-2')
        self.assertEqual(sweep.mask_pass_of('mask', None, '2'), 'mask-2')
        self.assertEqual(sweep.mask_pass_of('mask', '1', '1'), 'mask')
        self.assertEqual(sweep.mask_pass_of('read', None, None), 'read')
        for args in (('mask', '2', '1'), ('mask', '1', '2'), ('read', '2', None),
                     ('mask', None, '3')):
            with self.assertRaises(SystemExit):
                sweep.mask_pass_of(*args)

    def unit_args(self, **kw):
        a = dict(session=os.path.join(self.d, 'u'), out=None, bootloader=None, testos=None,
                 unit_label=None, dry_run=False, watch_hwerr=False, allow_fault_reset=False,
                 first_block_only=False, port=None, resume=False, skip_hung=False,
                 emu_records=None, pass_='mask-2', records=None, clear_status=False,
                 owners_go=None)
        a.update(kw)
        return argparse.Namespace(**a)

    def with_fake_build(self, fn):
        def refuse(*a, **k):
            raise AssertionError('a device was opened')
        allow = self.regs()
        blocks, data = sweep.mask_plan(allow)
        spec = dict(name='mask-2', info=INFO, image=IMAGE, blocks=blocks, plan=data,
                    rows=sweep.mask_rows, flags=sweep.ARG_ARMED, plan_hash='0' * 16,
                    allow=allow, clear=False)
        saved = sweep.UnitLink, sweep.testos_mon, sweep.pass_spec
        sweep.UnitLink = sweep.testos_mon = refuse
        sweep.pass_spec = lambda *a, **k: spec
        out, err = io.StringIO(), io.StringIO()
        try:
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = fn()
        finally:
            sweep.UnitLink, sweep.testos_mon, sweep.pass_spec = saved
        return code, out.getvalue(), err.getvalue(), allow

    def test_it_will_not_start_without_the_go_for_tier_2(self):
        for go in (None, '1'):
            code, out, err, allow = self.with_fake_build(
                lambda: sweep.unit(self.unit_args(owners_go=go)))
            self.assertEqual(code, 2)
            self.assertIn('%s 2' % sweep.OWNERS_GO, err)
            self.assertIn('nothing was opened', err)
            for a, _, _, _, _ in allow:
                self.assertIn('%08x' % a, out)

    def test_the_dry_run_lists_every_register_and_opens_nothing(self):
        code, out, _, allow = self.with_fake_build(
            lambda: sweep.unit(self.unit_args(dry_run=True)))
        self.assertEqual(code, 0)
        self.assertIn('tier 2 of writes.tsv', out)
        self.assertIn('WRITES each of these %d registers' % len(allow), out)
        for a, _, _, p, _ in allow:
            self.assertIn('%08x' % a, out)
        self.assertIn('no device was opened', out)
        runs = [x for x in out.splitlines() if x[:5].strip().isdigit() and ' run ' in x]
        self.assertEqual(len(runs), 7)

    def test_a_tier_2_session_with_the_stand_in(self):
        allow = self.regs()
        blocks, data = sweep.mask_plan(allow)
        # registers at rest as the unit's read pass saw them (0, HADC0_CHAN_MSK ff00), but
        # one CAN word whose upper half is set: busy, so not written
        regs = {a: 0 for a, *_ in allow}
        regs.update({0x20074004: 0xFF00, 0x2006C7FC: 0x10000})
        fake = sweep.FakeMonitor(regs=regs, w1c={0x2004302C: 0xFFFFFFFF},
                                 allow=allow)
        s = sweep.Session(sweep.ChannelLink(fake), IMAGE, INFO, data, blocks,
                          os.path.join(self.d, 't2'), os.path.join(self.d, 't2.tsv'),
                          dict(META, pass_='mask-2'), say=self.said.append, pass_='mask-2',
                          rows=sweep.mask_rows, flags=sweep.ARG_ARMED)
        _, rows = sweep.read_records(s.run())
        self.assertEqual(rows[(0x2004D000, 32, 'save')][2], ['pattern=fcffbbfe'])
        self.assertEqual(rows[(0x20074004, 32, 'restore')], ('ok', '0000ff00', ['restore=held']))
        self.assertEqual(rows[(0x2004302C, 32, 'ones')][1], '00000000', 'W1C at 0 stays 0')
        written = {a for a, _ in fake.writes}
        self.assertEqual(written, {a for a, *_ in allow} - {0x2006C7FC})
        self.assertIn('busy', rows[(0x2006C7FC, 32, 'save')][2])
        for a, v in fake.writes:
            k = {r[0]: r[4] for r in allow}[a]
            self.assertTrue(v & k == 0 or v == 0, 'no kept-clear bit written as 1')


class MaskBits(MaskTier2):
    """The single-bit pass (mask-bits): tier 2's routine and list, one bit a write."""

    def spec(self):
        allow = self.regs()
        blocks, data = sweep.bits_plan(allow)
        return dict(name='mask-bits', info=INFO, image=IMAGE, blocks=blocks, plan=data,
                    rows=sweep.bits_rows, flags=sweep.ARG_ARMED, plan_hash='0' * 16,
                    allow=allow, clear=False)

    def with_fake_build(self, fn):
        def refuse(*a, **k):
            raise AssertionError('a device was opened')
        spec = self.spec()
        saved = sweep.UnitLink, sweep.testos_mon, sweep.pass_spec
        sweep.UnitLink = sweep.testos_mon = refuse
        sweep.pass_spec = lambda *a, **k: spec
        out, err = io.StringIO(), io.StringIO()
        try:
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = fn()
        except AssertionError as e:
            code = str(e)
        finally:
            sweep.UnitLink, sweep.testos_mon, sweep.pass_spec = saved
        return code, out.getvalue(), err.getvalue(), spec['allow']

    def unit_args(self, **kw):
        return super().unit_args(**dict(dict(pass_='mask-bits'), **kw))

    def test_the_routine_is_mask_2s(self):
        allow = self.regs()
        self.assertEqual(sweep.MODES['mask-bits'], sweep.MODES['mask-2'])
        self.assertEqual(sweep.pass_tables('mask-bits', allow), sweep.pass_tables('mask-2', allow))
        self.assertEqual(sweep.MASK_PASSES['mask-bits'], '2')
        self.assertIn('mask-bits', sweep.PASSES)
        _, data = sweep.mask_plan(allow)
        self.assertEqual(hashlib.sha256(data).hexdigest()[:16], 'bfcea64154e94582')

    def test_the_plan(self):
        blocks, data = sweep.bits_plan(self.regs())
        self.assertEqual([lst[0][0] for _, lst in blocks],
                         [0x2004D028, 0x2004D0A8, 0x2006304C, 0x20070000, 0x20070004,
                          0x20070010])
        for _, lst in blocks:
            a, _, _, r = lst[0]
            self.assertEqual(len({x[0] for x in lst}), 1, 'one register a block')
            pats = [x[3]['pattern'] for x in lst]
            self.assertTrue(all(bin(p).count('1') == 1 for p in pats), 'one bit a write')
            self.assertFalse(any(p & r['keep'] for p in pats), 'never a kept-clear bit')
            self.assertEqual(len(pats), 32 - bin(r['keep']).count('1'))
        cfg = [lst for _, lst in blocks if lst[0][0] == 0x20070000][0]
        self.assertNotIn(1, [x[3]['pattern'] for x in cfg], 'CNT0_CFG.EN never written')
        magic, _, mode, groups, n = struct.unpack_from('<5I', data)
        self.assertEqual((magic, mode, groups, n), (sweep.PLAN2_MAGIC, 2, 6, 191))
        with self.assertRaises(SystemExit):
            sweep.bits_plan(self.regs(), regs=[(0x20004010, 'SEC0_FCTL')])   # not on tier 2

    def test_the_pass_names(self):
        self.assertEqual(sweep.mask_pass_of('mask', '2', None), 'mask-2')
        self.assertEqual(sweep.mask_pass_of('mask', None, '2'), 'mask-2')
        self.assertEqual(sweep.mask_pass_of('mask-bits', None, '2'), 'mask-bits')
        with self.assertRaises(SystemExit):
            sweep.mask_pass_of('mask-bits', '2', None)

    def test_it_will_not_start_without_the_go_for_tier_2(self):
        for go in (None, '1'):
            code, out, err, allow = self.with_fake_build(
                lambda: sweep.unit(self.unit_args(owners_go=go)))
            self.assertEqual(code, 2)
            self.assertIn('%s 2' % sweep.OWNERS_GO, err)
            self.assertIn('nothing was opened', err)
        code, out, err, allow = self.with_fake_build(
            lambda: sweep.unit(self.unit_args(owners_go='2')))
        self.assertEqual(code, 'a device was opened')

    def test_the_dry_run_lists_every_register_and_opens_nothing(self):
        code, out, _, allow = self.with_fake_build(
            lambda: sweep.unit(self.unit_args(dry_run=True)))
        self.assertEqual(code, 0)
        self.assertIn('the routine is mask-2\'s', out)
        self.assertIn('the plan WRITES only these 6 registers, one bit at a time', out)
        self.assertIn('20070000 CNT0_CFG         bits fffffffe, 31 writes of one bit', out)
        self.assertIn('no device was opened', out)
        runs = [x for x in out.splitlines() if x[:5].strip().isdigit() and ' run ' in x]
        self.assertEqual(len(runs), 6)

    def test_a_tier_2_session_with_the_stand_in(self):
        spec = self.spec()
        allow = spec['allow']
        regs = {a: 0 for a, *_ in allow}
        # CNT0_DEBNCE keeps bits 15 and 4:0, IMSK 14:0, as the unit showed
        fake = sweep.FakeMonitor(regs=regs, allow=allow,
                                 ro={0x20070010: 0xFFFF7FE0, 0x20070004: 0xFFFF8000})
        s = sweep.Session(sweep.ChannelLink(fake), IMAGE, INFO, spec['plan'], spec['blocks'],
                          os.path.join(self.d, 'b'), os.path.join(self.d, 'b.tsv'),
                          dict(META, pass_='mask-bits'), say=self.said.append,
                          pass_='mask-bits', rows=sweep.bits_rows, flags=sweep.ARG_ARMED)
        out = s.run()
        _, rows = sweep.read_records(out)
        self.assertEqual(rows[(0x20070010, 32, 'b15.ones')][1], '00008000')
        self.assertEqual(rows[(0x20070010, 32, 'b16.ones')][1], '00000000')
        self.assertEqual(rows[(0x20070000, 32, 'b01.save')][2], ['pattern=00000002'])
        self.assertNotIn((0x20070000, 32, 'b00.save'), rows)
        self.assertEqual(len([k for k in rows if k[2].endswith('.restore')]), 191)
        self.assertTrue(all(v[2][0] == 'restore=held' for k, v in rows.items()
                            if k[2].endswith('.restore')))
        written = {a for a, _ in fake.writes}
        self.assertEqual(written, {lst[0][0] for _, lst in spec['blocks']})
        for a, v in fake.writes:
            self.assertTrue(bin(v).count('1') <= 1, 'one bit or 0 (the saved value is 0)')
        text = sweep.mask_facts_text(out)
        self.assertIn('20070010 ffffffff 0000801f -', text)
        self.assertIn('20070004 ffffffff 00007fff -', text)


FRAME_LINE = re.compile(r'^ *\d+ (ping|last|peek|poke|srun) ')


def slave_fake(**kw):
    """The master's stand-in monitor with a stand-in slave behind its MON_BUS."""
    return sweep.FakeMonitor(slave=sweep.FakeMonitor(deny=sweep.deny_ranges('slave'), **kw))


class SlavePass(SessionCase):
    def slave_session(self, fake, blocks=None, name='s', **kw):
        blocks = blocks or small_blocks()
        return sweep.SlaveSession(sweep.ChannelLink(fake), IMAGE, INFO, sweep.plan_bytes(blocks),
                                  blocks, os.path.join(self.d, name),
                                  os.path.join(self.d, name + '.tsv'), dict(META, core='slave'),
                                  say=self.said.append, core='slave', **kw)

    def test_a_program_is_testos_mons_session(self):
        # Monitor.session's program (waffle-boot tools/testos_mon.py), for one session
        hdr = struct.pack('<BBHII', 0x0E, 0, 0, 0x89F10000, 0)
        theirs = (b's\x01' + b't' + bytes([len(hdr)]) + hdr + b'w\x00'
                  + struct.pack('<I', 500000) + b's\x00' + b'w\x01' + struct.pack('<I', 500000)
                  + b's\x01' + b'r\x08' + b'w\x00' + struct.pack('<I', 500000) + b's\x00'
                  + b'c\x00')
        self.assertEqual(sweep.bus_program([(sweep.S_PEEK, 0x89F10000, 0, 500000)]), theirs)
        most = [(sweep.S_POKE, sweep.BASE + 4 * k, k, sweep.RISE_US)
                for k in range(sweep.BUS_SESSIONS)]
        prog = sweep.bus_program(most)
        self.assertLessEqual(len(prog), 248)
        self.assertEqual(sweep.bus_sessions(prog), most)
        self.assertLessEqual(sweep.SESSION_OUT * sweep.BUS_SESSIONS + 1, 248)
        for bad in (theirs[:-2] + b'd' + struct.pack('<I', 5) + b'c\x00',      # a delay
                    b'T' + theirs,                                            # raw SPI0 set-up
                    theirs.replace(b'\x0e\x00', b'\x0a\x00', 1),              # another request
                    theirs[:-2]):                                             # no c0
            with self.assertRaises(ValueError):
                sweep.bus_sessions(bad)
        with self.assertRaises(ValueError):
            sweep.bus_program(most + most[:1])

    def test_the_slave_plan(self):
        blocks = sweep.slave_probes()
        _, rows = sweep.read_records(sweep.FIXTURE)
        ok = {(a, w // 8) for (a, w, _), (r, _, _) in rows.items() if r == 'ok'}
        out = [(0x20004000, 0x20004FFF), (0x20040000, 0x200400FF), (0x20055000, 0x20058FFF),
               (0x20076000, 0x20076FFF), (0x20080000, 0x20085FFF), (0x40000000, 0x4FFFFFFF),
               (0x20075000, 0x20075FFF)]
        n = 0
        for name, lst in blocks:
            self.assertLessEqual(len(lst), sweep.SLAVE_BLOCK)
            self.assertEqual(len({name.split()[0] for name in [name]}), 1)
            for a, k, c, _ in lst:
                n += 1
                self.assertIn((a, k), ok, '%08x read ok on the master' % a)
                self.assertNotIn(c, ('skip', 'labelled'))
                for s_, e in out:
                    self.assertFalse(a <= e and a + k - 1 >= s_, '%08x is left out' % a)
        self.assertGreater(n, 1500)
        words = sweep.slave_probes(words_only=True)
        self.assertTrue(all(k == 4 and a % 4 == 0 for _, lst in words for a, k, _, _ in lst))
        self.assertGreater(sum(len(lst) for _, lst in words), 1400)
        self.assertTrue(blocks[-1][0].startswith('USB0'))
        self.assertTrue(blocks[0][0].startswith('RCU0'))
        # the master's read pass is untouched by the slave's
        data = sweep.plan_bytes(sweep.probes('master'))
        self.assertEqual(hashlib.sha256(data).hexdigest()[:16], 'bca0d108668b0df8')

    def test_a_whole_slave_session_matches_the_masters_routine(self):
        regs = {0x20001000: 5, 0x20001004: 5, 0x20002008: 0x1234}
        fake = slave_fake(regs=regs)
        s = self.slave_session(fake)
        out = s.run()
        ref = self.session(sweep.FakeMonitor(regs=regs), name='m').run()
        strip = lambda t: [x for x in t.splitlines() if not x.startswith('# ')]  # noqa: E731
        self.assertEqual(strip(self.read(out)), strip(self.read(ref)))
        self.assertIn('# core slave', self.read(out))
        # to the master: PING, LAST and BUS only; to the slave: PEEK, POKE, SRUN
        self.assertEqual(set(fake.ops), {sweep.MON_PING, sweep.MON_LAST, sweep.MON_BUS})
        self.assertEqual(set(fake.slave.ops), {sweep.S_PEEK, sweep.S_POKE, sweep.S_SRUN})
        self.assertEqual(fake.slave.ops.count(sweep.S_SRUN), len(small_blocks()))
        self.assertIsNone(fake.note, 'no RUN, so no run note')
        for _, p in s.sent:
            if p[0] == sweep.MON_BUS:
                for cmd, a0, _, _ in sweep.bus_sessions(p[1:]):
                    if cmd == sweep.S_POKE:
                        self.assertTrue(sweep.BASE <= a0 < sweep.RES_ADDR)

    def test_the_guard(self):
        s = self.slave_session(slave_fake())
        def prog(*ss):
            # sessions joined by hand: bus_program itself makes no more than BUS_SESSIONS
            return bytes([sweep.MON_BUS]) + b''.join(
                sweep.bus_program([x])[:-2] for x in ss) + b'c\x00'
        R = sweep.RISE_US
        for p in (prog((sweep.S_PEEK, 0x20057000, 0, R)),                 # an MMR of the slave
                  prog((sweep.S_POKE, sweep.RES_ADDR, 0, R)),             # past the plan
                  prog((sweep.S_POKE, 0x20004010, 0, R)),                 # a register
                  prog((sweep.S_SRUN, ENTRY, sweep.ARG_WATCH, sweep.SRUN_US)),
                  prog((sweep.S_SRUN, ENTRY + 4, 0, sweep.SRUN_US)),
                  prog((sweep.S_SRUN, ENTRY, 0, sweep.SRUN_US), (sweep.S_PEEK, sweep.RES_ADDR, 0, R)),
                  prog((sweep.S_PEEK, sweep.SEC_FCTL, 0, R), (sweep.S_PEEK, sweep.SEC_SCTL7, 0, R)),
                  bytes([sweep.MON_BUS]) + b'T' + bytes(9) + b'c\x00',
                  bytes([sweep.MON_RUN]) + struct.pack('<III', ENTRY, 0, sweep.RUN_MS),
                  bytes([sweep.MON_LOAD]) + struct.pack('<I', sweep.BASE) + b'\0' * 4,
                  bytes([sweep.MON_READ]) + struct.pack('<IB', sweep.RES_ADDR, 1),
                  bytes([2]) + bytes(8),
                  bytes([sweep.MON_LAST, 1])):
            with self.assertRaises(sweep.Stop, msg=p[:8].hex()):
                s.guard(p)
        for p in (prog((sweep.S_PEEK, sweep.SEC_FCTL, 0, R)),
                  prog((sweep.S_PEEK, sweep.SEC_SCTL7, 0, R)),
                  prog((sweep.S_PEEK, sweep.RES_ADDR, 0, R)),
                  prog((sweep.S_POKE, sweep.BASE, 1, R)),
                  prog((sweep.S_SRUN, ENTRY, 3 | sweep.ARG_EMPTY, sweep.SRUN_US)),
                  bytes([sweep.MON_PING]), bytes([sweep.MON_LAST, 0])):
            s.guard(p)

    def test_a_block_that_hangs_the_slave_then_resume(self):
        fake = slave_fake(hang=1)
        e = self.stop(self.slave_session(fake))
        self.assertEqual(e.code, 2)
        for words in ('THE SLAVE DID NOT ANSWER BLOCK 1', 'power switch', '--resume',
                      'no RUN'):
            self.assertIn(words, str(e))
        s = self.slave_session(fake)
        self.assertEqual(self.states(s), {0: 'done', 1: 'hung'})
        # still stuck (no power switch): the PEEKs of the pre-flight find no slave; nothing loaded
        n = len(fake.slave.ops)
        e = self.stop(s, resume=True)
        self.assertEqual(e.code, 2)
        self.assertIn('PEEK of 20004010', str(e))
        self.assertEqual(len(fake.slave.ops), n)
        # after the power switch: loaded again, block 1 left out, the rest done
        s = self.slave_session(slave_fake())
        out = s.run(resume=True)
        st = self.states(s)
        self.assertEqual(st[1], 'hung')
        self.assertTrue(all(v == 'done' for b, v in st.items() if b != 1))
        _, rows = sweep.read_records(out)
        self.assertEqual(rows[(0x20002000, 32, 'r')][0], 'hang')
        self.assertEqual(rows[(0x20001000, 32, 'r')][0], 'ok')

    def test_a_block_left_running_by_a_lost_host(self):
        fake = slave_fake()
        s = self.slave_session(fake)
        s.run(first_only=True)
        log = s.load_log()
        log['state']['1'] = 'running'
        log['next'] = 1
        s.log = log
        s.save_log()
        fake.slave.dead = True
        e = self.stop(self.slave_session(fake), resume=True)
        self.assertEqual(e.code, 2)
        self.assertEqual(self.states(self.slave_session(fake))[1], 'hung')

    def test_the_slaves_sec_would_reset(self):
        e = self.stop(self.slave_session(slave_fake(fault_reset=True)))
        self.assertIn('slave\'s SEC would reset', str(e))

    def unit_args(self, **kw):
        a = dict(session=os.path.join(self.d, 'u'), out=None, bootloader=None, testos=None,
                 unit_label=None, dry_run=False, watch_hwerr=False, allow_fault_reset=False,
                 first_block_only=False, port=None, resume=False, skip_hung=False,
                 emu_records=None, pass_='read', records=None, core='slave', slave_srun=False)
        a.update(kw)
        return argparse.Namespace(**a)

    def with_fake_build(self, fn):
        def refuse(*a, **k):
            raise AssertionError('a device was opened')

        def spec_of(records=None, way='peek'):
            blocks = sweep.slave_probes(words_only=way == 'peek')
            return dict(name='read', core='slave', way=way, info=INFO, image=IMAGE,
                        blocks=blocks, plan=sweep.plan_bytes(blocks), plan_hash='0' * 16,
                        rows=sweep.rows_from, flags=0)
        blocks = spec_of()['blocks']
        saved = sweep.UnitLink, sweep.testos_mon, sweep.slave_spec
        sweep.UnitLink = sweep.testos_mon = refuse
        sweep.slave_spec = spec_of
        out, err = io.StringIO(), io.StringIO()
        try:
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = fn()
        finally:
            sweep.UnitLink, sweep.testos_mon, sweep.slave_spec = saved
        return code, out.getvalue(), err.getvalue(), blocks

    def test_the_dry_run_opens_nothing(self):
        code, out, _, blocks = self.with_fake_build(
            lambda: sweep.slave_unit(self.unit_args(dry_run=True)))
        self.assertEqual(code, 0)
        self.assertIn('no device was opened', out)
        self.assertIn('left out on the slave', out)
        frames = [x.split() for x in out.splitlines() if FRAME_LINE.match(x)]
        n = sum(len(lst) for _, lst in blocks)
        self.assertEqual([f[1] for f in frames[:2]], ['ping', 'last'])
        self.assertEqual(len(frames), 2 + 3 + 2 * n)
        self.assertTrue(all(f[1] == 'peek' and f[3] == 'PEEK' for f in frames[2:]))
        code, out, _, _ = self.with_fake_build(
            lambda: sweep.slave_unit(self.unit_args(dry_run=True, first_block_only=True)))
        frames = [x for x in out.splitlines() if FRAME_LINE.match(x)]
        self.assertEqual(len(frames), 2 + 3 + 2 * len(blocks[0][1]))
        # the srun way: not with the test OS the unit has, and nothing opened
        with tempfile.NamedTemporaryFile() as f:
            f.write(b'not the test OS')
            f.flush()
            saved = sweep.TESTOS_WITHOUT_SRUN
            sweep.TESTOS_WITHOUT_SRUN = {sweep.sha16(f.name)}
            try:
                with self.assertRaises(SystemExit) as cm:
                    self.with_fake_build(lambda: sweep.slave_unit(self.unit_args(
                        dry_run=True, slave_srun=True, testos=f.name)))
            finally:
                sweep.TESTOS_WITHOUT_SRUN = saved
            self.assertIn('predates', str(cm.exception))
            code, out, _, _ = self.with_fake_build(lambda: sweep.slave_unit(self.unit_args(
                dry_run=True, slave_srun=True, testos=f.name, first_block_only=True)))
            self.assertEqual(code, 0)
            frames = [FRAME_LINE.match(x) for x in out.splitlines()]
            self.assertEqual([m.group(1) for m in frames if m].count('srun'), 1)
        with self.assertRaises(SystemExit):
            self.with_fake_build(lambda: sweep.slave_unit(self.unit_args(slave_srun=True)))

    def test_only_the_read_pass_and_no_watch(self):
        for kw in (dict(pass_='mask'), dict(watch_hwerr=True)):
            with self.assertRaises(SystemExit):
                self.with_fake_build(lambda: sweep.slave_unit(self.unit_args(**kw)))


def word_blocks():
    return [(name, [x for x in lst if x[1] == 4 and x[2] is None]) for name, lst in small_blocks()]


class SlavePeek(SessionCase):
    def peek_session(self, fake, blocks=None, name='p', **kw):
        blocks = blocks or word_blocks()
        return sweep.PeekSession(sweep.ChannelLink(fake), b'', dict(entry=0, sha='peek-test'),
                                 sweep.plan_bytes(blocks), blocks, os.path.join(self.d, name),
                                 os.path.join(self.d, name + '.tsv'), dict(META, core='slave'),
                                 say=self.said.append, core='slave', **kw)

    def test_a_whole_session_reads_what_the_routine_would(self):
        regs = {0x20001000: 5, 0x20001004: 5, 0x20002000: 0x1234}
        fake = slave_fake(regs=regs)
        s = self.peek_session(fake)
        out = s.run()
        ref = self.session(sweep.FakeMonitor(regs=regs), word_blocks(), name='m').run()
        strip = lambda t: [x for x in t.splitlines() if not x.startswith('# ')]  # noqa: E731
        self.assertEqual(strip(self.read(out)), strip(self.read(ref)))
        self.assertEqual(set(fake.ops), {sweep.MON_PING, sweep.MON_LAST, sweep.MON_BUS})
        self.assertEqual(set(fake.slave.ops), {sweep.S_PEEK})
        n = sum(len(lst) for _, lst in word_blocks())
        self.assertEqual(len(fake.slave.ops), 3 + 2 * n)
        self.assertIsNone(fake.note)

    def test_the_guard(self):
        s = self.peek_session(slave_fake())
        R = sweep.RISE_US
        prog = lambda *x: bytes([sweep.MON_BUS]) + sweep.bus_program([x])  # noqa: E731
        for p in (prog(sweep.S_PEEK, 0x20001040, 0, R),          # not in the plan
                  prog(sweep.S_PEEK, 0x20057000, 0, R),
                  prog(sweep.S_PEEK, 0x20001000, 0, R + 1),
                  prog(sweep.S_POKE, sweep.BASE, 0, R),
                  prog(sweep.S_SRUN, sweep.BASE, 0, sweep.SRUN_US),
                  bytes([sweep.MON_RUN]) + struct.pack('<III', sweep.BASE, 0, sweep.RUN_MS),
                  bytes([sweep.MON_READ]) + struct.pack('<IB', 0x20001000, 1),
                  bytes([sweep.MON_LAST, 1])):
            with self.assertRaises(sweep.Stop, msg=p[:8].hex()):
                s.guard(p)
        for a in (0x20001000, 0x1FC00000, sweep.SEC_FCTL, sweep.SEC_SCTL7, sweep.LIVE_ADDR):
            s.guard(prog(sweep.S_PEEK, a, 0, R))

    def test_a_register_that_stops_the_slave_then_resume(self):
        bad = 0x20002000
        fake = slave_fake(faults={bad: 0x2E})
        e = self.stop(self.peek_session(fake))
        self.assertEqual(e.code, 2)
        for words in ('THE SLAVE DID NOT ANSWER BLOCK 1 (page 20002000) AT 20002000',
                      'power switch', '--resume', 'no RUN'):
            self.assertIn(words, str(e))
        s = self.peek_session(fake)
        log = s.load_log()
        self.assertEqual(log['bad'], [bad])
        self.assertEqual(self.states(s), {0: 'done', 1: 'failed'})
        # not switched off yet: the first PEEK finds no slave, and nothing else is sent
        n = len(fake.slave.ops)
        e = self.stop(s, resume=True)
        self.assertEqual(e.code, 2)
        self.assertIn('before anything else', str(e))
        self.assertEqual(len(fake.slave.ops), n)
        # switched off and on: block 1 again without the register, then the rest
        fake = slave_fake(faults={bad: 0x2E})
        s = self.peek_session(fake)
        out = s.run(resume=True)
        self.assertTrue(all(v == 'done' for v in self.states(s).values()))
        self.assertNotIn(bad, [a for a in fake.slave.ops])
        _, rows = sweep.read_records(out)
        self.assertEqual(rows[(bad, 32, 'r')], ('hang', '-', ['reason=slave stopped']))
        self.assertEqual(rows[(0x20001000, 32, 'r')][0], 'ok')
        self.assertEqual(len(rows), sum(len(lst) for _, lst in word_blocks()))

    def test_a_session_the_host_lost_leaves_its_register_out(self):
        fake = slave_fake()
        s = self.peek_session(fake)
        s.run(first_only=True)
        log = s.load_log()
        log['state']['1'] = 'running'
        log['next'], log['at'] = 1, 0x20002000
        s.log = log
        s.save_log()
        s = self.peek_session(slave_fake())
        out = s.run(resume=True)
        self.assertEqual(s.load_log()['bad'], [0x20002000])
        _, rows = sweep.read_records(out)
        self.assertEqual(rows[(0x20002000, 32, 'r')][0], 'hang')

    def test_a_lost_reply_of_the_master_is_asked_again(self):
        # request 6 is the first register's PEEK (PING, LAST, three checks before it)
        fake = slave_fake()
        fake.drop = {6}
        out = self.peek_session(fake).run()
        self.assertTrue(os.path.exists(out))

    def test_the_slaves_sec_would_reset(self):
        e = self.stop(self.peek_session(slave_fake(fault_reset=True)))
        self.assertIn('slave\'s SEC would reset', str(e))

    def test_no_skip_hung(self):
        e = self.stop(self.peek_session(slave_fake()), skip_hung=True)
        self.assertIn('--resume leaves out', str(e))


CASE_HEAD = 'tier case-timer\ntimer 7\n'
SAVES = ''.join('  save %s\n' % r for r in ('TMR_CFG', 'TMR_PER', 'TMR_WID', 'TMR_DLY',
                                            'DATA_IMSK', 'STAT_IMSK', 'STOP_CFG'))


class CaseCompiler(unittest.TestCase):
    """The case compiler's refusals, on small case files."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.d = self.tmp.name

    def tearDown(self):
        self.tmp.cleanup()

    def compile(self, body, saves=True):
        p = write(self.d, 't.case', CASE_HEAD + 'case X\n' + (SAVES if saves else '') + body
                  + 'end\n')
        return sweep.compile_cases('case-timer', path=p)

    def refused(self, body, text, saves=True):
        with self.assertRaises(sweep.CaseError) as cm:
            self.compile(body, saves)
        self.assertIn(text, str(cm.exception))

    def test_a_write_outside_the_tier(self):
        self.refused('  wr TMR6_CFG 0x0800\n', "not in writes.tsv's case-timer rows")
        self.refused('  wr 0x20057000 0\n', "not in writes.tsv's case-timer rows")    # SPI2
        self.refused('  wr TIMER0_RUN TBIT\n', "not in writes.tsv's case-timer rows")
        self.refused('  wr TRG_MSK 0xff\n', "not in writes.tsv's case-timer rows")

    def test_a_write_without_its_save(self):
        self.refused('  wr TMR_PER 5\n', 'no `save TMR7_PER` before it', saves=False)
        self.refused('  wr STOP_CFG_SET TBIT\n', 'no `save TIMER0_STOP_CFG`', saves=False)

    def test_outdis_cleared_and_the_kept_clear_bits(self):
        self.refused('  wr TMR_CFG 0x003c\n', 'OUTDIS')
        self.refused('  wr TMR_CFG 0x093c\n', 'sets kept-clear bits 00000100')    # CLKSEL
        self.refused('  wr TMR_CFG 0x0880c\n', 'sets kept-clear bits 00008000')   # EMURUN
        self.refused('  wr TMR_CFG 0x0805\n', 'TMODE 5')                          # an input mode

    def test_another_timers_run_bit(self):
        self.refused('  wr RUN_SET 0xc0\n', 'sets kept-clear bits 00000040')
        self.refused('  wr RUN_CLR 0x01\n', 'sets kept-clear bits 00000001')
        self.refused('  wr DATA_ILAT 0xff\n', 'sets kept-clear bits 0000007f')
        self.refused('  wr DATA_IMSK 0x00\n', 'clears kept-set bits 0000007f')

    def test_put_back_only_registers(self):
        self.refused('  wr STOP_CFG 0x80\n', 'sets kept-clear bits')
        self.refused('  wr STOP_CFG 0\n', 'clears kept-set bits')

    def test_reads_and_bounds(self):
        self.refused('  rd 0x20057000\n', "not in the tier's read ranges")         # SPI2
        self.refused('  rd 0x200d0000\n', "not in the tier's read ranges")         # USB0
        self.refused('  cli 900000\n  sti\n', 'the bound is 1 to 800000 cycles')
        self.refused('  cli 1000\n  wait 5000\n  sti\n', 'more than its 1000')
        self.refused('  cli 1000\n', 'ends with a cli window or a loop open')
        self.refused('  sti\n', 'sti without cli')
        self.refused('  poll RUN TBIT 0 0\n', 'a poll needs a bound')
        self.refused('  wait 30000000\n', 'more than its 20000000')
        self.refused('  poll RUN TBIT 0 100 ; time from=nowhere sclk=1\n', 'no label')
        self.refused('  loop 2\n  loop 2\n  loop 2\n  next\n  next\n  next\n', 'deeper than two')

    def test_a_good_case_and_its_plan(self):
        cases, data = self.compile('  wr TMR_CFG 0x083c\n  wr TMR_PER 100\n'
                                   '  wr RUN_SET TBIT @go\n'
                                   '  poll DATA_ILAT TBIT TBIT 1000 ; time from=go sclk=100\n')
        c = cases[0]
        self.assertTrue(c['writes'])
        magic, version, mode, count, nwords = struct.unpack_from('<5I', data)
        self.assertEqual((magic, mode, count), (sweep.CASE_MAGIC, sweep.CASE_MODE, 1))
        self.assertEqual(struct.unpack_from('<3I', data, 20), (0, 7, 1))
        self.assertEqual(len(data), 20 + 12 + 4 * nwords)
        ops = [o['op'] for o in c['ops']]
        self.assertEqual(ops[-1], 'end')
        self.assertEqual(c['ops'][-2]['words'][1:], [sweep.TIMER0 + 0x2C, 0x80, 0x80, 1000])

    def test_the_timer_file(self):
        cases, data = sweep.compile_cases('case-timer')
        names = [c['name'] for c in cases]
        self.assertEqual(names[0], 'T0')
        self.assertFalse(cases[0]['writes'], 'T0 writes nothing')
        self.assertTrue(all(c['writes'] for c in cases[1:]))
        self.assertEqual(names, ['T0', 'T1', 'T2', 'T3a', 'T3b', 'T3c', 'T3d', 'T4', 'T5', 'T6',
                                 'T7', 'T8', 'T9', 'T10', 'T11'])
        allow = {a[0] for a in sweep.case_allow('case-timer')}
        for c in cases:
            for o in c['ops']:
                if o['op'] == 'wr':
                    self.assertIn(o['addr'], allow)


class CaseTier(unittest.TestCase):
    """writes.tsv's case-timer rows."""

    def test_only_timer_7_and_the_shared_registers(self):
        allow = sweep.case_allow('case-timer')
        addrs = {a for a, *_ in allow}
        self.assertTrue(all(0x20043000 <= a < 0x20043060 or sweep.tmr(7, 'CFG') <= a <=
                            sweep.tmr(7, 'DLY') for a in addrs))
        self.assertNotIn(sweep.TIMER0 + 4, addrs, 'TIMER0_RUN: a write reaches every timer')
        self.assertNotIn(sweep.tmr(7, 'CNT'), addrs)
        self.assertNotIn(sweep.TIMER0 + 0x24, addrs, 'TRG_MSK')
        self.assertNotIn(sweep.TIMER0 + 0x28, addrs, 'TRG_IE')
        cfg = [x for x in allow if x[1] == 'TMR7_CFG'][0]
        self.assertEqual((cfg[2], cfg[3]), (0xFFFF8740, 0x800))       # OUTDIS always set
        for a, name, clear, keep, kind, *_ in allow:
            if name.endswith(('_SET', '_CLR', '_ILAT')):
                self.assertEqual(clear, 0xFFFFFF7F, name)              # timer 7's bit only

    def test_the_mask_pass_is_unchanged(self):
        regs = sweep.mask_registers()
        self.assertEqual(len([a for a, *_ in regs if 0x20043000 <= a < 0x20044000]), 43)
        self.assertEqual(sweep.write_rule(sweep.ranges(os.path.join(HERE, 'writes.tsv'),
                                                       'master'), 0x20043008)[0], 'deny')

    def test_a_deny_row_wins(self):
        with tempfile.TemporaryDirectory() as d:
            src = open(os.path.join(HERE, 'writes.tsv')).read()
            p = write(d, 'w.tsv', src + '20043140\t20043143\tmaster\tdeny\t-\t-\ttest\n')
            with self.assertRaises(SystemExit) as cm:
                sweep.case_allow('case-timer', writes_path=p)
            self.assertIn('a deny wins', str(cm.exception))


class CasePass(SessionCase):
    """The case pass's session against the stand-in monitor's model of cases.S."""

    def spec(self, armed=True, only=None, path=None):
        saved = sweep.case_image
        sweep.case_image = lambda name, core, allow: (INFO, IMAGE)
        try:
            with contextlib.redirect_stdout(io.StringIO()):
                return sweep.case_spec('case-timer', armed=armed, only=only, path=path)
        finally:
            sweep.case_image = saved

    def session(self, fake, spec, name='c', flags=None):
        return sweep.Session(sweep.ChannelLink(fake), IMAGE, INFO, spec['plan'], spec['blocks'],
                             os.path.join(self.d, name), os.path.join(self.d, name + '.tsv'),
                             dict(META, pass_='case-timer'), say=self.said.append,
                             pass_='case-timer', rows=spec['rows'],
                             flags=spec['flags'] if flags is None else flags)

    def fake(self, **kw):
        regs = sweep.case_regs()
        regs.update(kw.pop('regs', {}))
        return sweep.FakeMonitor(regs=regs, **kw)

    def rows(self, out):
        return {r[1] + ('' if r[2] is None else '.%d' % r[2]) if r[1] not in (
            'pin', 'end', 'abort', 'stop', 'restore') else r[1] + ':%08x' % r[3]: r
            for r in sweep.case_file_rows(out)[1] if r[0] == self.case}

    def test_unarmed_only_t0_and_nothing_written(self):
        spec = self.spec(armed=False)
        self.assertEqual([c['name'] for c in spec['cases']], ['T0'])
        self.assertEqual(spec['flags'], 0)
        fake = self.fake()
        out = self.session(fake, spec).run()
        self.assertEqual(fake.writes, [])
        self.case = 'T0'
        r = self.rows(out)
        self.assertEqual(r['end:00000000'][4], 'done')
        self.assertEqual(r['1.0'][5], '00000000')            # TIMER0_RUN
        s = self.session(fake, spec, name='g')
        with self.assertRaises(sweep.Stop):                   # no armed bit in this session
            s.guard(bytes([sweep.MON_RUN]) + struct.pack('<III', ENTRY, sweep.ARG_ARMED,
                                                         sweep.RUN_MS))

    def test_armed_every_case_runs_and_is_put_back(self):
        spec = self.spec(armed=True)
        fake = self.fake()
        before = dict(fake.regs)
        out = self.session(fake, spec).run()
        allow = {a for a, *_ in spec['allow']}
        self.assertTrue(fake.writes)
        self.assertTrue(all(a in allow for a, _ in fake.writes),
                        [hex(a) for a, _ in fake.writes if a not in allow])
        for a, *_ in spec['allow']:
            if a in before:
                self.assertEqual(fake.regs.get(a), before[a], hex(a))
        self.assertEqual(fake.regs.get(sweep.TIMER0 + 4, 0), 0, 'every timer stopped')
        _, rows = sweep.case_file_rows(out)
        ends = {r[0]: r[4] for r in rows if r[1] == 'end'}
        self.assertEqual(set(ends.values()), {'done'}, ends)
        self.assertFalse([r for r in rows if r[4] in ('RESTORE-FAILED', 'STOP-FAILED')])
        # the stand-in's timer: IRQMODE 1, 2, 3 request at D, D+W and P (T4)
        self.case = 'T4'
        r = self.rows(out)
        t = [int(r['%d.0' % k][6]['cyc']) for k in (15, 16)]
        self.assertAlmostEqual((t[1] - t[0]) / 4, 4000, delta=40)

    def test_the_pin_check_refuses(self):
        spec = self.spec(armed=True)
        fake = self.fake(regs={0x20040000: 0x4050})          # PA_04 given to a peripheral
        e = self.stop(self.session(fake, spec))
        self.assertIn('PORT_FER bit is set', str(e))
        self.assertEqual(fake.writes, [])

    def test_a_running_timer_refuses(self):
        spec = self.spec(armed=True, only=['T1'])
        fake = self.fake(regs={sweep.TIMER0 + 4: 0x01})
        e = self.stop(self.session(fake, spec))
        self.assertIn('a timer is running', str(e))
        self.assertEqual(fake.writes, [])

    def test_a_poll_timeout_aborts_into_the_restore(self):
        p = write(self.d, 't.case', CASE_HEAD + 'case X\n' + SAVES + '  wr TMR_PER 77\n'
                  '  poll RUN TBIT TBIT 5000\n  wr TMR_DLY 5\nend\n')
        spec = self.spec(path=p)
        fake = self.fake()
        out = self.session(fake, spec).run()
        self.case = 'X'
        r = self.rows(out)
        self.assertEqual(r['end:00000000'][4], 'aborted')
        abort = [v for k, v in r.items() if k.startswith('abort')][0]
        self.assertEqual(abort[6]['reason'], 'poll-timeout')
        self.assertNotIn((sweep.tmr(7, 'DLY'), 5), fake.writes, 'nothing after the abort')
        self.assertEqual(fake.regs[sweep.tmr(7, 'PER')], 0, 'put back')

    def test_an_exception_aborts_into_the_restore(self):
        p = write(self.d, 't.case', CASE_HEAD + 'case X\n' + SAVES + '  wr TMR_PER 77\n'
                  '  rd TMR_CNT\n  wr TMR_DLY 5\nend\n')
        spec = self.spec(path=p)
        fake = self.fake(faults={sweep.tmr(7, 'CNT'): 0x24})
        out = self.session(fake, spec).run()
        self.case = 'X'
        abort = [v for k, v in self.rows(out).items() if k.startswith('abort')][0]
        self.assertEqual((abort[6]['reason'], abort[6]['cause']), ('exception', '24'))
        self.assertEqual(fake.regs[sweep.tmr(7, 'PER')], 0)

    def test_a_failed_restore_stops_the_session(self):
        spec = self.spec(armed=True, only=['T3a'])
        # DATA_IMSK bit 7 as a write-1-to-clear bit: writing back the saved ff clears it
        fake = self.fake(w1c={sweep.TIMER0 + 0x1C: 0x80})
        s = self.session(fake, spec)
        e = self.stop(s)
        self.assertEqual(e.code, 3)
        self.assertIn('A RESTORE FAILED', str(e))
        self.assertIn('TIMER0_DATA_IMSK restore: saved 000000ff, read back 0000007f', str(e))
        self.assertEqual(self.states(s), {0: 'restore-failed'})
        e = self.stop(self.session(fake, spec), resume=True)
        self.assertIn('restore failed in block 0', str(e))

    def test_an_unarmed_run_of_a_writing_case_writes_nothing(self):
        spec = self.spec(armed=True, only=['T1'])
        fake = self.fake()
        e = self.stop(self.session(fake, spec, flags=0))
        self.assertIn('not armed', str(e))
        self.assertEqual(fake.writes, [])

    def unit_args(self, **kw):
        a = dict(session=os.path.join(self.d, 'u'), out=None, bootloader=None, testos=None,
                 unit_label=None, dry_run=False, watch_hwerr=False, allow_fault_reset=False,
                 first_block_only=False, first_case_only=False, port=None, resume=False,
                 skip_hung=False, emu_records=None, pass_='case-timer', records=None,
                 clear_status=False, owners_go=None, cases=None)
        a.update(kw)
        return argparse.Namespace(**a)

    def run_unit(self, **kw):
        def refuse(*a, **k):
            raise AssertionError('a device was opened')
        saved = sweep.UnitLink, sweep.testos_mon, sweep.case_image
        sweep.UnitLink = sweep.testos_mon = refuse
        sweep.case_image = lambda name, core, allow: (INFO, IMAGE)
        out, err = io.StringIO(), io.StringIO()
        try:
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = sweep.unit(self.unit_args(**kw))
        except AssertionError as e:
            code = str(e)
        finally:
            sweep.UnitLink, sweep.testos_mon, sweep.case_image = saved
        return code, out.getvalue(), err.getvalue()

    def test_the_owners_go_names_the_tier(self):
        code, out, err = self.run_unit(owners_go='1')
        self.assertEqual(code, 2)
        self.assertIn('nothing was opened', err.lower())
        # the write list with its forced bits is printed before anything is opened
        code, out, err = self.run_unit(owners_go='case-timer', cases='T1,T4')
        self.assertEqual(code, 'a device was opened')
        self.assertIn('TMR7_CFG', out)
        self.assertIn('keep set 00000800', out)
        self.assertIn('ARMED', out)
        # without the go only T0 would run, unarmed
        code, out, err = self.run_unit()
        self.assertEqual(code, 'a device was opened')
        self.assertIn('only the cases that write nothing run (T0)', out)
        code, out, err = self.run_unit(cases='T4')
        self.assertEqual(code, 2)

    def test_the_dry_run_prints_and_opens_nothing(self):
        for go in (None, 'case-timer'):
            code, out, err = self.run_unit(dry_run=True, owners_go=go)
            self.assertEqual(code, 0, err)
            self.assertIn('no device was opened', out)
            self.assertIn('keep clear ffff8740 keep set 00000800', out)
            runs = [x for x in out.splitlines() if x[:5].strip().isdigit() and ' run ' in x]
            self.assertEqual(len(runs), 1 if go is None else 15)
        code, out, err = self.run_unit(dry_run=True, owners_go='case-timer',
                                       first_case_only=True)
        runs = [x for x in out.splitlines() if x[:5].strip().isdigit() and ' run ' in x]
        self.assertEqual(len(runs), 1)

    def test_compare_a_case_pass(self):
        spec = self.spec(armed=True, only=['T0', 'T4'])
        u = self.session(self.fake(), spec, name='u').run()
        e = self.session(self.fake(), spec, name='e').run()
        text, ok = sweep.case_report(u, e)
        self.assertTrue(ok, text)
        self.assertIn('| T4 | done | done |', text)
        self.assertIn('4000 sclk from @start', text)
        # a value that differs is a difference, unless the known list has it
        src = open(e).read().replace('T0.1.0\tok\t00000000', 'T0.1.0\tok\t00000080')
        e2 = write(self.d, 'e2.tsv', src)
        text, ok = sweep.case_report(u, e2)
        self.assertFalse(ok)
        k = write(self.d, 'k.tsv', 'case\tstep\treason\nT0\t1\ttest\n')
        text, ok = sweep.case_report(u, e2, k)
        self.assertTrue(ok, text)
        self.assertIn('differs (known)', text)

    @unittest.skipUnless(os.environ.get('BFIN_GNU_BIN') and os.environ.get('EMU_XY'),
                         'needs BFIN_GNU_BIN and EMU_XY')
    def test_the_case_routine_in_emu_xy(self):
        # the real routine under `emu-xy cost call`: unarmed writes nothing, the list and its
        # masks, the pin check, the restore after an exception, a failed restore, the bounds
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertTrue(sweep.selftest_cases(), out.getvalue())


class CaseSecondSet(CasePass):
    """The second set of timer cases: case-timer2 (timer 7 again) and case-timer6 (timer 6),
    each its own tier, rows, routine build and plan; case-timer's are unchanged."""

    def spec(self, armed=True, only=None, path=None, tier='case-timer6'):
        saved = sweep.case_image
        sweep.case_image = lambda name, core, allow: (INFO, IMAGE)
        try:
            with contextlib.redirect_stdout(io.StringIO()):
                return sweep.case_spec(tier, armed=armed, only=only, path=path)
        finally:
            sweep.case_image = saved

    def session(self, fake, spec, name='c', flags=None):
        return sweep.Session(sweep.ChannelLink(fake), IMAGE, INFO, spec['plan'], spec['blocks'],
                             os.path.join(self.d, name), os.path.join(self.d, name + '.tsv'),
                             dict(META, pass_=spec['name']), say=self.said.append,
                             pass_=spec['name'], rows=spec['rows'],
                             flags=spec['flags'] if flags is None else flags)

    def fake(self, tier='case-timer6', **kw):
        regs = sweep.case_regs()
        regs.update(kw.pop('regs', {}))
        return sweep.FakeMonitor(regs=regs, case_tier=tier, case_allow=sweep.case_allow(tier),
                                 **kw)

    def compile6(self, body):
        p = write(self.d, 't.case', 'tier case-timer6\ntimer 6\ncase X\n' + SAVES + body + 'end\n')
        return sweep.compile_cases('case-timer6', path=p)

    def refused6(self, body, text):
        with self.assertRaises(sweep.CaseError) as cm:
            self.compile6(body)
        self.assertIn(text, str(cm.exception))

    def test_the_pass_names_and_files(self):
        for t in ('case-timer2', 'case-timer6'):
            self.assertIn(t, sweep.PASSES)
        self.assertEqual(sweep.PASSES[:5], ['read', 'dense', 'fault-status', 'mask', 'case-timer'])
        names = [c['name'] for c in sweep.compile_cases('case-timer2')[0]]
        self.assertEqual(names, ['T6', 'T8m', 'T13'])
        names = [c['name'] for c in sweep.compile_cases('case-timer6')[0]]
        self.assertEqual(names, ['U0', 'U1', 'U2', 'U3', 'U4'])
        cases, _ = sweep.compile_cases('case-timer6')
        self.assertFalse(cases[0]['writes'], 'U0 writes nothing')
        self.assertTrue(all(c['writes'] for c in cases[1:]))

    def test_the_lists(self):
        for tier, n in (('case-timer2', 7), ('case-timer6', 6)):
            allow = sweep.case_allow(tier)
            addrs = {a for a, *_ in allow}
            self.assertTrue(all(0x20043000 <= a < 0x20043060 or sweep.tmr(n, 'CFG') <= a <=
                                sweep.tmr(n, 'DLY') for a in addrs), tier)
            for bad in (sweep.TIMER0 + 4, sweep.TIMER0 + 0x24, sweep.TIMER0 + 0x28,
                        sweep.TIMER0 + 0x38, sweep.TIMER0 + 0x3C, sweep.TIMER0 + 0x40,
                        sweep.tmr(n, 'CNT')):
                self.assertNotIn(bad, addrs, '%s %08x' % (tier, bad))
            cfg = [x for x in allow if x[1] == 'TMR%d_CFG' % n][0]
            self.assertEqual((cfg[2], cfg[3]), (0xFFFFF740, 0x800), tier)   # OUTDIS, no BxEN
            for a, name, clear, keep, kind, *_ in allow:
                if name.endswith(('_SET', '_CLR', '_ILAT')):
                    self.assertEqual(clear, ~(1 << n) & 0xFFFFFFFF, name)
                if name.endswith('_IMSK'):
                    self.assertEqual((clear, keep), (0xFFFFFF00, 0xFF & ~(1 << n)), name)
        self.assertEqual(sweep.CASE_TIERS['case-timer6']['pins'][6][1:3], (0x20040000, 1 << 11))

    def test_case_timer_is_unchanged(self):
        allow = sweep.case_allow('case-timer')
        self.assertEqual(len(allow), 16)
        self.assertEqual([c['name'] for c in sweep.compile_cases('case-timer')[0]][-1], 'T11')

    def test_the_timer_6_compiler_refusals(self):
        self.refused6('  wr 0x20043140 0x0800\n', "not in writes.tsv's case-timer6 rows")
        self.refused6('  wr RUN_SET 0x80\n', 'sets kept-clear bits 00000080')     # timer 7
        self.refused6('  wr RUN_SET 0x01\n', 'sets kept-clear bits 00000001')     # timer 0
        self.refused6('  wr DATA_IMSK 0x00\n', 'clears kept-set bits 000000bf')
        self.refused6('  wr TMR_CFG 0x003c\n', 'OUTDIS')
        self.refused6('  wr TMR_CFG 0x183c\n', 'sets kept-clear bits 00001000')   # BPEREN
        self.refused6('  wr TMR_CFG 0x0805\n', 'TMODE 5')                         # an input mode
        self.refused6('  wr BCAST_PER 5\n', "not in writes.tsv's case-timer6 rows")
        cases, data = self.compile6('  wr TMR_CFG 0x083c\n  wr RUN_SET TBIT\n')
        self.assertEqual(struct.unpack_from('<3I', data, 20), (0, 6, 1))

    def test_armed_every_case_runs_and_is_put_back(self):
        for tier in ('case-timer6', 'case-timer2'):
            spec = self.spec(armed=True, tier=tier)
            fake = self.fake(tier=tier)
            before = dict(fake.regs)
            out = self.session(fake, spec, name=tier).run()
            allow = {a for a, *_ in spec['allow']}
            self.assertTrue(fake.writes)
            self.assertTrue(all(a in allow for a, _ in fake.writes), tier)
            for a, *_ in spec['allow']:
                if a in before:
                    self.assertEqual(fake.regs.get(a), before[a], '%s %08x' % (tier, a))
            self.assertEqual(fake.regs.get(sweep.TIMER0 + 4, 0), 0, 'every timer stopped')
            _, rows = sweep.case_file_rows(out)
            ends = {r[0]: r[4] for r in rows if r[1] == 'end'}
            self.assertEqual(set(ends.values()), {'done'}, (tier, ends))
            other = 0x80 if tier == 'case-timer6' else 0x40
            self.assertFalse([w for w in fake.writes if w[0] in (
                sweep.TIMER0 + 8, sweep.TIMER0 + 0xC, sweep.TIMER0 + 0x14, sweep.TIMER0 + 0x18)
                and w[1] & other], tier)

    def test_unarmed_only_t0_and_nothing_written(self):
        spec = self.spec(armed=False)
        self.assertEqual([c['name'] for c in spec['cases']], ['U0'])
        fake = self.fake()
        self.session(fake, spec).run()
        self.assertEqual(fake.writes, [])
        self.assertEqual(self.spec(armed=False, tier='case-timer2')['cases'], [])

    def test_the_pin_check_refuses(self):
        spec = self.spec(armed=True)
        fake = self.fake(regs={0x20040000: 0x4840})          # PA_11 given to a peripheral
        e = self.stop(self.session(fake, spec))
        self.assertIn('PORT_FER bit is set', str(e))
        self.assertEqual(fake.writes, [])
        # timer 7's pin routed is no matter to timer 6's cases
        fake = self.fake(regs={0x20040000: 0x4050})
        spec = self.spec(armed=True, only=['U1'])
        self.session(fake, spec, name='p7').run()
        self.assertTrue(fake.writes)

    def test_a_running_timer_refuses(self):
        spec = self.spec(armed=True, only=['U1'])
        fake = self.fake(regs={sweep.TIMER0 + 4: 0x80})
        e = self.stop(self.session(fake, spec))
        self.assertIn('a timer is running', str(e))
        self.assertEqual(fake.writes, [])

    def test_a_poll_timeout_aborts_into_the_restore(self):
        p = write(self.d, 't.case', 'tier case-timer6\ntimer 6\ncase X\n' + SAVES +
                  '  wr TMR_PER 77\n  poll RUN TBIT TBIT 5000\n  wr TMR_DLY 5\nend\n')
        spec = self.spec(path=p)
        fake = self.fake()
        out = self.session(fake, spec).run()
        self.case = 'X'
        r = self.rows(out)
        self.assertEqual(r['end:00000000'][4], 'aborted')
        self.assertNotIn((sweep.tmr(6, 'DLY'), 5), fake.writes)
        self.assertEqual(fake.regs[sweep.tmr(6, 'PER')], 0, 'put back')

    def test_an_exception_aborts_into_the_restore(self):
        p = write(self.d, 't.case', 'tier case-timer6\ntimer 6\ncase X\n' + SAVES +
                  '  wr TMR_PER 77\n  rd TMR_CNT\n  wr TMR_DLY 5\nend\n')
        spec = self.spec(path=p)
        fake = self.fake(faults={sweep.tmr(6, 'CNT'): 0x24})
        out = self.session(fake, spec).run()
        self.case = 'X'
        abort = [v for k, v in self.rows(out).items() if k.startswith('abort')][0]
        self.assertEqual((abort[6]['reason'], abort[6]['cause']), ('exception', '24'))
        self.assertEqual(fake.regs[sweep.tmr(6, 'PER')], 0)

    def test_a_failed_restore_stops_the_session(self):
        spec = self.spec(armed=True, only=['U1'])
        fake = self.fake(w1c={sweep.TIMER0 + 0x1C: 0x80})
        s = self.session(fake, spec)
        e = self.stop(s)
        self.assertEqual(e.code, 3)
        self.assertIn('A RESTORE FAILED', str(e))
        self.assertEqual(self.states(s), {0: 'restore-failed'})

    def test_an_unarmed_run_of_a_writing_case_writes_nothing(self):
        spec = self.spec(armed=True, only=['U1'])
        fake = self.fake()
        e = self.stop(self.session(fake, spec, flags=0))
        self.assertIn('not armed', str(e))
        self.assertEqual(fake.writes, [])

    def test_the_owners_go_names_the_tier(self):
        for tier in ('case-timer2', 'case-timer6'):
            code, out, err = self.run_unit(pass_=tier, owners_go='case-timer')
            self.assertEqual(code, 2, tier)
            self.assertIn('nothing was opened', err.lower())
            code, out, err = self.run_unit(pass_=tier, owners_go=tier)
            self.assertEqual(code, 'a device was opened')
            self.assertIn('ARMED', out)
        code, out, err = self.run_unit(pass_='case-timer2')
        self.assertEqual(code, 2, 'every case of the second set writes')
        code, out, err = self.run_unit(pass_='case-timer6', cases='U3')
        self.assertEqual(code, 2)

    def test_the_dry_run_prints_and_opens_nothing(self):
        for tier, n, cases in (('case-timer2', 7, 3), ('case-timer6', 6, 5)):
            code, out, err = self.run_unit(pass_=tier, dry_run=True, owners_go=tier)
            self.assertEqual(code, 0, err)
            self.assertIn('no device was opened', out)
            self.assertIn('TMR%d_CFG               keep clear fffff740 keep set 00000800' % n, out)
            runs = [x for x in out.splitlines() if x[:5].strip().isdigit() and ' run ' in x]
            self.assertEqual(len(runs), cases, tier)
        code, out, err = self.run_unit(pass_='case-timer6', dry_run=True)
        self.assertEqual(code, 0, err)
        runs = [x for x in out.splitlines() if x[:5].strip().isdigit() and ' run ' in x]
        self.assertEqual(len(runs), 1)

    def test_compare_a_case_pass(self):
        spec = self.spec(armed=True, only=['U0', 'U3'])
        u = self.session(self.fake(), spec, name='u').run()
        e = self.session(self.fake(), spec, name='e').run()
        text, ok = sweep.case_report(u, e)
        self.assertTrue(ok, text)
        self.assertIn('| U3 | done | done |', text)

    @unittest.skipUnless(os.environ.get('BFIN_GNU_BIN') and os.environ.get('EMU_XY'),
                         'needs BFIN_GNU_BIN and EMU_XY')
    def test_the_case_routine_in_emu_xy(self):
        for tier in ('case-timer2', 'case-timer6'):
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertTrue(sweep.selftest_cases(tier), out.getvalue())


class CoreTimer(SessionCase):
    """The core timer's tier, case-coretimer: its own rows, the core MMRs' deny row lifted for
    it alone, IMASK bit 6 checked clear before every case's first write."""

    spec = CaseSecondSet.spec
    session = CaseSecondSet.session

    def fake(self, **kw):
        return CaseSecondSet.fake(self, tier='case-coretimer', **kw)

    def compileK(self, body, saves='  save TCNTL\n'):
        p = write(self.d, 't.case', 'tier case-coretimer\ntimer 6\ncase X\n' + saves + body +
                  'end\n')
        return sweep.compile_cases('case-coretimer', path=p)

    def test_the_list_and_the_lifted_deny_row(self):
        allow = sweep.case_allow('case-coretimer')
        got = {name: (a, clear, keep) for a, name, clear, keep, *_ in allow}
        self.assertEqual(got['TCNTL'], (0x1FC03000, 0xFFFFFFF0, 0))
        self.assertEqual(got['TSCALE'][1], 0xFFFFFF00)
        self.assertEqual(got['ILAT'], (0x1FC0210C, 0xFFFFFFBF, 0))
        self.assertNotIn('IMASK', got)
        core = {a for a, *_ in allow if 0x1FC00000 <= a < 0x20000000}
        self.assertEqual(core, {0x1FC03000, 0x1FC03004, 0x1FC03008, 0x1FC0300C, 0x1FC0210C})
        # no other tier lifts it: a core-timer row in another tier's name is refused
        w = os.path.join(self.d, 'w.tsv')
        with open(os.path.join(sweep.HERE, 'writes.tsv')) as f:
            text = f.read()
        with open(w, 'w') as f:
            f.write(text + '1fc03000\t1fc03003\tmaster\tcase\tcase-timer6\tfffffff0\tx\t-\n')
        with self.assertRaises(SystemExit) as cm:
            sweep.case_allow('case-timer6', writes_path=w)
        self.assertIn('touches a deny row', str(cm.exception))

    def test_the_cases_compile(self):
        cases, _ = sweep.compile_cases('case-coretimer')
        self.assertEqual([c['name'] for c in cases], ['K0', 'K1', 'K2', 'K3', 'K4'])
        self.assertFalse(cases[0]['writes'])
        self.assertTrue(all(c['writes'] for c in cases[1:]))

    def test_a_write_before_the_imask_check_is_refused(self):
        with self.assertRaises(sweep.CaseError) as cm:
            self.compileK('  wr TCNTL 0x1\n')
        self.assertIn('the tier needs it first', str(cm.exception))
        with self.assertRaises(sweep.CaseError) as cm:
            self.compileK('  wr TCNTL 0x1\n  check IMASK 0x40 0\n')
        self.assertIn('the tier needs it first', str(cm.exception))
        self.compileK('  check IMASK 0x40 0\n  wr TCNTL 0x1\n')
        self.compileK('  rd TCNTL\n')                       # reads only: no check needed

    def test_the_compiler_refusals(self):
        def refused(body, text):
            with self.assertRaises(sweep.CaseError) as cm:
                self.compileK('  check IMASK 0x40 0\n' + body)
            self.assertIn(text, str(cm.exception))
        refused('  wr IMASK 0x885f\n', "not in writes.tsv's case-coretimer rows")
        refused('  wr IPEND 0\n', "not in writes.tsv's case-coretimer rows")
        refused('  wr TCNTL 0x13\n', 'sets kept-clear bits 00000010')
        refused('  wr ILAT 0xc0\n', 'sets kept-clear bits 00000080')
        refused('  wr TMR_CFG 0x083c\n', "not in writes.tsv's case-coretimer rows")
        refused('  wr RUN_SET TBIT\n', "not in writes.tsv's case-coretimer rows")
        refused('  wr 0x1fc02000 0\n', "not in writes.tsv's case-coretimer rows")

    def test_armed_every_case_runs_and_is_put_back(self):
        spec = self.spec(armed=True, tier='case-coretimer')
        fake = self.fake()
        before = dict(fake.regs)
        out = self.session(fake, spec, name='k').run()
        allow = {a for a, *_ in spec['allow']}
        self.assertTrue(fake.writes)
        self.assertTrue(all(a in allow for a, _ in fake.writes))
        self.assertNotIn(0x1FC02104, {a for a, _ in fake.writes}, 'IMASK never written')
        self.assertEqual(fake.regs.get(0x1FC03000, 0), 0, 'TCNTL put back to 0')
        self.assertEqual(fake.regs.get(0x1FC02104), before[0x1FC02104])
        _, rows = sweep.case_file_rows(out)
        ends = {r[0]: r[4] for r in rows if r[1] == 'end'}
        # the stand-in has no core timer: K3 and K4's polls of INT time out into the restore
        self.assertEqual(ends, dict(K0='done', K1='done', K2='done', K3='aborted',
                                    K4='aborted'))
        self.assertEqual(fake.regs.get(0x1FC0210C), 0, 'ILAT bit 6 acknowledged')

    def test_ivg6_unmasked_or_the_timer_on_refuses_before_any_write(self):
        for regs in ({0x1FC02104: 0x885F}, {0x1FC03000: 0x3}):
            spec = self.spec(armed=True, only=['K1'], tier='case-coretimer')
            fake = self.fake(regs=regs)
            e = self.stop(self.session(fake, spec, name='u%x' % min(regs)))
            self.assertIn('IVG6 is unmasked', str(e))
            self.assertEqual(fake.writes, [], regs)

    def test_the_precheck_is_in_this_build_only(self):
        self.assertEqual(sweep.precheck_lines(()), [])
        lines = sweep.case_tables('case-coretimer', sweep.case_allow('case-coretimer'))
        self.assertIn('\tLDI R0, 0x1fc02104', lines['PRECHECK'])
        self.assertIn('\tLDI R0, 0x1fc03000', lines['PRECHECK'])
        self.assertEqual(sweep.case_tables('case-timer', sweep.case_allow('case-timer'))[
            'PRECHECK'], [])

    def test_unarmed_only_k0(self):
        spec = self.spec(armed=False, tier='case-coretimer')
        self.assertEqual([c['name'] for c in spec['cases']], ['K0'])
        fake = self.fake()
        self.session(fake, spec).run()
        self.assertEqual(fake.writes, [])

    def test_the_other_tiers_are_unchanged(self):
        for t in ('case-timer', 'case-timer2', 'case-timer6'):
            core = [a for a, *_ in sweep.case_allow(t) if 0x1FC00000 <= a < 0x20000000]
            self.assertFalse(core, t)
            self.assertNotIn('precheck', sweep.CASE_TIERS[t])
            self.assertNotIn('deny_lifted', sweep.CASE_TIERS[t])
        self.assertEqual(len(sweep.case_allow('case-timer')), 16)


SEC_PLAN = '743a67435cb80c31'
MDMA_SAVES = ''.join('  save %s\n' % r for r in (
    ['DMA%d_%s' % (c, x) for c in (16, 17) for x in sweep.DMA_REGS + ('CFG',)] +
    ['SEC0_SCTL54', 'SEC0_SCTL55']))


class Mdma0(SessionCase):
    """MDMA0's tier, case-mdma0: its rows, the windows every address and count is bounded to,
    the routine's guard on a start, the fill and flush ops, and the other tiers unchanged."""

    spec = CaseSecondSet.spec
    session = CaseSecondSet.session
    rows = CasePass.rows
    unit_args = CasePass.unit_args
    run_unit = CasePass.run_unit

    def fake(self, **kw):
        return CaseSecondSet.fake(self, tier='case-mdma0', **kw)

    def compileM(self, body, saves=MDMA_SAVES):
        p = write(self.d, 't.case', 'tier case-mdma0\ntimer 6\ncase X\n' + saves + body +
                  'end\n')
        return sweep.compile_cases('case-mdma0', path=p)

    def refusedM(self, body, text):
        with self.assertRaises(sweep.CaseError) as cm:
            self.compileM(body)
        self.assertIn(text, str(cm.exception))

    def file_body(self, block):
        """The ops of a block of cases/mdma0.case, as case-file lines."""
        with open(os.path.join(sweep.HERE, 'cases', 'mdma0.case')) as f:
            text = f.read()
        body = text.split('block %s\n' % block)[1].split('endblock')[0]
        return body

    def test_the_cases_compile(self):
        cases, data = sweep.compile_cases('case-mdma0')
        self.assertEqual([c['name'] for c in cases],
                         ['M0'] + ['M%d' % k for k in range(1, 12)])
        self.assertFalse(cases[0]['writes'])
        self.assertTrue(all(c['writes'] for c in cases[1:]))
        self.assertIn('case-mdma0', sweep.PASSES)

    def test_every_reachable_byte_is_in_the_windows(self):
        """The rows' masks: the largest start plus the largest extent of a work unit (2-D,
        every count and step at its largest) stays inside each 32 KiB window, and every
        descriptor pointer is one exact word of the descriptor area."""
        allow = {name: (a, clear, keep) for a, name, clear, keep, *_ in
                 sweep.case_allow('case-mdma0')}

        def most(name):
            a, clear, keep = allow[name]
            return ~clear & 0xFFFFFFFF

        def least(name):
            return allow[name][2]
        for ch, base in ((16, sweep.MDMA_SRC), (17, sweep.MDMA_DST)):
            for pre in ('DMA%d_' % ch, ('LSRC_' if ch == 16 else 'LDST_'),
                        ('ASRC_' if ch == 16 else 'ADST_')):
                a = pre + ('ADDRSTART' if pre.startswith('DMA') else 'ADDR')
                lo, hi = least(a), most(a)
                self.assertEqual(lo, base, a)
                xc, xm = most(pre + 'XCNT'), most(pre + 'XMOD')
                yc, ym = most(pre + 'YCNT'), most(pre + 'YMOD')
                extent = yc * (xc * xm + ym) + 8         # an 8-byte word at the last address
                self.assertLess(hi + extent, base + sweep.MDMA_WIN, a)
                self.assertGreaterEqual(xm, 0)
                for neg in (pre + 'XMOD', pre + 'YMOD'):
                    self.assertTrue(allow[neg][1] & 0x80000000, '%s: no negative step' % neg)
        for name, (a, clear, keep) in allow.items():
            if name.endswith(('_NXT', '_CUR')) and 'XCNT' not in name and 'ADDR' not in name:
                self.assertEqual(clear | keep, 0xFFFFFFFF, name)        # one value only
                self.assertTrue(sweep.MDMA_DESC <= keep < sweep.MDMA_DESC_END, name)
        # CADDR (start from ADDR_CUR), TWAIT, TRIG and the reserved bits are kept clear in
        # every CFG; a descriptor's CFG is stop flow with NDSIZE 0
        for name in ('DMA16_CFG', 'DMA17_CFG', 'LSRC_CFG', 'LDST_CFG', 'ASRC_CFG', 'ADST_CFG'):
            clear = allow[name][1]
            self.assertEqual(clear & 0xF9C08CC8, 0xF9C08CC8, name)
            if not name.startswith('DMA'):
                self.assertEqual(clear & 0x77000, 0x77000, name)
        self.assertTrue(allow['DMA16_CFG'][1] & 2, 'the source never writes memory')
        self.assertEqual(allow['DMA17_CFG'][2], 2, 'the destination never reads it')
        # SEC: SEN and ES only
        self.assertEqual(allow['SEC0_SCTL55'][1], 0xFFFFFFF3)

    def test_the_lifted_deny_rows_are_this_tiers_alone(self):
        allow = sweep.case_allow('case-mdma0')
        addrs = {a for a, *_ in allow}
        self.assertFalse([a for a in addrs if 0x20080000 <= a < 0x2008C000 or
                          0x2008E000 <= a < 0x200B0000], 'no other DMA channel')
        self.assertFalse([a for a in addrs if 0x20004000 <= a < 0x20005000 and
                          a not in (0x200049B0, 0x200049B4, 0x200049B8, 0x200049BC)])
        self.assertFalse([a for a in addrs if 0x20055000 <= a < 0x20058000], 'no SPI')
        self.assertFalse([a for a in addrs if 0x89F00000 <= a < sweep.MDMA_DESC])
        for t in ('case-timer', 'case-timer2', 'case-timer6', 'case-coretimer'):
            w = os.path.join(self.d, 'w.tsv')
            with open(os.path.join(sweep.HERE, 'writes.tsv')) as f:
                text = f.read()
            with open(w, 'w') as f:
                f.write(text + '2008c008\t2008c00b\tmaster\tcase\t%s\tfffffffe\tx\t-\n' % t)
            with self.assertRaises(SystemExit) as cm:
                sweep.case_allow(t, writes_path=w)
            self.assertIn('touches a deny row', str(cm.exception))

    def test_the_compiler_refusals(self):
        r = self.refusedM
        r('  wr DMA16_ADDRSTART 0x89fe1000\n', 'sets kept-clear bits 00001000')
        r('  wr DMA17_ADDRSTART 0x89fe0000\n', 'clears kept-set bits 00008000')
        r('  wr DMA16_ADDRSTART 0x20004000\n', 'sets kept-clear bits')
        r('  wr DMA16_XCNT 512\n', 'sets kept-clear bits 00000200')
        r('  wr DMA16_XCNT 0\n', 'a count of 0')
        r('  wr DMA17_YCNT 0\n', 'a count of 0')
        r('  wr DMA16_XMOD 0xfffffffc\n', 'sets kept-clear bits')
        r('  wr DMA16_DSCPTR_NXT 0x89ff0040\n', 'sets kept-clear bits')
        r('  wr DMA16_CFG 0x00000223\n', 'sets kept-clear bits 00000002')       # WNR
        r('  wr DMA17_CFG 0x00000221\n', 'clears kept-set bits 00000002')
        r('  wr DMA16_CFG 0x00000229\n', 'sets kept-clear bits 00000008')       # CADDR
        r('  wr DMA16_CFG 0x00008221\n', 'sets kept-clear bits 00008000')       # TWAIT
        r('  wr DMA16_CFG 0x00001221\n', 'FLOW 1')                              # autobuffer
        r('  wr DMA16_CFG 0x00074221\n', 'NDSIZE 7')
        r('  wr LSRC_CFG 0x00004221\n', 'sets kept-clear bits 00004000')        # a list goes on
        r('  wr LSRC_NXT 0x89ff0040\n', 'sets kept-clear bits')
        r('  wr DMA4_CFG 0\n', "not in writes.tsv's case-mdma0 rows")
        r('  wr DMA18_CFG 0\n', "not in writes.tsv's case-mdma0 rows")
        r('  wr SEC0_SCTL55 0x5\n', 'sets kept-clear bits 00000001')          # IEN
        r('  wr SEC0_SCTL55 0x6\n', 'sets kept-clear bits 00000002')          # FEN
        r('  wr SEC0_SCTL48 0x0\n', "not in writes.tsv's case-mdma0 rows")    # UART0
        r('  wr SEC0_FCTL 0\n', "not in writes.tsv's case-mdma0 rows")
        r('  wr 0x89f10000 0\n', "not in writes.tsv's case-mdma0 rows")       # results
        r('  fill 0x89f10000 4 0 0\n', 'outside the scratch windows')
        r('  fill 0x89ff0000 4 0 0\n', 'outside the scratch windows')          # descriptors
        r('  fill 0x89fefffc 2 0 0\n', 'outside the scratch windows')
        r('  fill MSRC 0x2001 0 0\n', 'outside the scratch windows')
        r('  flush 0x89f10000 32\n', 'outside')
        r('  flush 0x89ff00f0 32\n', 'outside')
        self.compileM('  fill MSRC 8192 0 1\n  flush MSRC 0x10100\n')
        with self.assertRaises(sweep.CaseError) as cm:
            p = write(self.d, 'x.case', 'tier case-timer6\ntimer 6\ncase X\n  flush 0x89fe0000 '
                      '32\nend\n')
            sweep.compile_cases('case-timer6', path=p)
        self.assertIn('no scratch window', str(cm.exception))

    def test_the_plan_contents(self):
        cases, data = sweep.compile_cases('case-mdma0')
        m1 = cases[1]
        fills = [o for o in m1['ops'] if o['op'] == 'fill']
        self.assertEqual(fills[0]['words'][1:], [sweep.MDMA_SRC, 1024, 0x03020100, 0x04040404])
        self.assertEqual(fills[0]['words'][0] & 0xFF, 14)
        flush = [o for o in m1['ops'] if o['op'] == 'flush']
        self.assertEqual(flush[0]['words'][0] & 0xFF, 15)
        # the start of each channel comes after every guarded word was written in the case
        start = next(k for k, o in enumerate(m1['ops']) if o['op'] == 'wr' and
                     o['addr'] == 0x2008C008)
        written = {o['addr'] for o in m1['ops'][:start] if o['op'] == 'wr'}
        g = {a for a, name, *_ in sweep.case_allow('case-mdma0')
             if name in sweep.CASE_TIERS['case-mdma0']['guard']}
        self.assertEqual(g - written, set())
        self.assertEqual(len(g), 40)
        tables = sweep.case_tables('case-mdma0', sweep.case_allow('case-mdma0'))
        self.assertEqual(tables['GTAB'][2], '\t.long 40')
        self.assertEqual(tables['EXTRATAB'], ['\t.long _op_fill, _op_flush'])
        self.assertEqual(tables['ACKVAL'], ['\tR1 = R0;'])
        self.assertEqual(sweep.constants3('case-mdma0')['OP_MAX'], 15)

    def test_the_other_tiers_build_as_before(self):
        for t in ('case-timer', 'case-timer2', 'case-timer6', 'case-coretimer'):
            tables = sweep.case_tables(t, sweep.case_allow(t))
            self.assertEqual(tables['ACKVAL'], ['\tR1 = [P5 + V_TBIT];'], t)
            for k in ('GUARD', 'EXTRAOPS', 'EXTRATAB', 'GTAB'):
                self.assertEqual(tables[k], [], (t, k))
            self.assertEqual(sweep.constants3(t)['OP_MAX'], 13, t)
            with self.assertRaises(sweep.CaseError):
                p = write(self.d, 'f.case', 'tier %s\ntimer %d\ncase X\n  fill 0x89fe0000 1 0 '
                          '0\nend\n' % (t, sweep.CASE_TIERS[t]['timers'][0]))
                sweep.compile_cases(t, path=p)
        # the plans of the tiers before this one: the same bytes as their unit fixtures ran
        for t, h in (('case-timer', '68a169db553898a4'), ('case-timer2', '50c078f33c4333b5'),
                     ('case-timer6', 'be1505691dfe3a5c'), ('case-coretimer', '0aa93a144af5d364')):
            _, data = sweep.compile_cases(t)
            self.assertEqual(hashlib.sha256(data).hexdigest()[:16], h, t)

    def test_armed_every_case_runs_and_is_put_back(self):
        spec = self.spec(armed=True, tier='case-mdma0')
        fake = self.fake()
        before = dict(fake.regs)
        out = self.session(fake, spec, name='m').run()
        allow = {a for a, *_ in spec['allow']}
        self.assertTrue(fake.writes)
        self.assertTrue(all(a in allow or sweep.MDMA_SRC <= a < sweep.MDMA_DESC
                            for a, _ in fake.writes))
        for a, name, clear, keep, kind, *_ in spec['allow']:
            if kind == sweep.KIND_STATE and a in before:
                self.assertEqual(fake.regs.get(a), before[a], name)
            if kind == sweep.KIND_STATE and a not in before:
                self.assertEqual(fake.regs.get(a, 0), 0, name)
        for a in (0x2008C030, 0x2008D030):
            self.assertEqual(fake.regs[a] & 7, 0, 'latches acknowledged')
        self.assertEqual(fake.regs.get(0x200049BC, 0) & 0x302, 0)
        _, rows = sweep.case_file_rows(out)
        ends = {r[0]: r[4] for r in rows if r[1] == 'end'}
        self.assertEqual(set(ends.values()), {'done'}, ends)
        # the stand-in copies in register mode: M1's destination words
        m1 = {(r[1], r[2]): r[5] for r in rows if r[0] == 'M1'}
        self.assertIn('03020100', m1.values())

    def test_the_guard_refuses_a_start_with_a_stale_word(self):
        """A start before every guarded word holds a value of its masks: refused by the
        routine (its stand-in here), the case aborts into its restore, nothing runs."""
        p = write(self.d, 't.case', 'tier case-mdma0\ntimer 6\ncase X\n' + MDMA_SAVES +
                  self.file_body('regs') + '  wr DMA16_CFG 0x221\nend\n')
        spec = self.spec(path=p, tier='case-mdma0')
        fake = self.fake(regs={0x89FF0004: 0x40000000})      # a wild descriptor word
        out = self.session(fake, spec).run()
        self.case = 'X'
        abort = [v for k, v in self.rows(out).items() if k.startswith('abort')][0]
        self.assertEqual(abort[6]['reason'], 'write-refused')
        self.assertIn('guarded', abort[6]['refusal'])
        self.assertNotIn((0x2008C008, 0x221), fake.writes)
        # with every word written first it goes through
        p = write(self.d, 'u.case', 'tier case-mdma0\ntimer 6\ncase X\n' + MDMA_SAVES +
                  self.file_body('slots') + self.file_body('regs') +
                  '  wr DMA16_CFG 0x221\nend\n')
        spec = self.spec(path=p, tier='case-mdma0')
        fake = self.fake(regs={0x89FF0004: 0x40000000})
        self.session(fake, spec, name='u').run()
        self.assertIn((0x2008C008, 0x221), fake.writes)

    def test_a_running_channels_fetched_pointer_passes_the_guard(self):
        """The unit's M7 and M8 (2026-12-21): the destination, enabled first in a descriptor
        flow, fetched its set and left DSCPTR_CUR past it, and the source's start was refused.
        While its channel is enabled the other channel's DSCPTR_CUR need only point inside the
        descriptor sets; the channel being started is held to its own exact value."""
        t = sweep.CASE_TIERS['case-mdma0']
        exact = (0x7600FF3F, 0x89FF00C0)
        on, off = (lambda c: 1), (lambda c: 0)
        self.assertEqual(sweep.guard_bounds(t, 'DMA17_DSCPTR_CUR', *exact, 0x2008C008, on),
                         (0x7600FF03, 0x89FF0000))
        self.assertEqual(sweep.guard_bounds(t, 'DMA17_DSCPTR_CUR', *exact, 0x2008D008, on), exact)
        self.assertEqual(sweep.guard_bounds(t, 'DMA17_DSCPTR_CUR', *exact, 0x2008C008, off), exact)
        self.assertEqual(sweep.guard_bounds(t, 'DMA17_XCNT', 0xFFFFFE00, 0, 0x2008C008, on),
                         (0xFFFFFE00, 0))
        inside = lambda v: v & 0x7600FF03 == 0 and v & 0x89FF0000 == 0x89FF0000
        for v in (0x89FF0054, 0x89FF00D0, 0x89FF0000, 0x89FF00FC):
            self.assertTrue(inside(v), hex(v))
        for v in (0x89FF0100, 0x89FF0052, 0x89FE00C0, 0x89FEFFFC):
            self.assertFalse(inside(v), hex(v))
        rows = sweep.guard_table(t, sweep.case_allow('case-mdma0'))
        self.assertIn('\t.long 0x2008d024, 0x7600ff3f, 0x89ff00c0, 0, 0x2008d008, 0x7600ff03, '
                      '0x89ff0000', rows)
        for name in ('M7', 'M8'):
            spec = self.spec(armed=True, only=[name], tier='case-mdma0')
            fake = self.fake()
            out = self.session(fake, spec, name=name.lower()).run()
            _, rows = sweep.case_file_rows(out)
            ends = {r[0]: r[4] for r in rows if r[1] == 'end'}
            self.assertEqual(ends, {name: 'done'})
            self.assertTrue(any(a == 0x2008C008 and v & 1 for a, v in fake.writes), name)

    def test_mdma0_busy_or_its_sources_in_use_refuses_before_any_write(self):
        for regs in ({0x2008C008: 1}, {0x2008D030: 0x6200}, {0x200049B8: 0x405},
                     {0x200049BC: 0x100}):
            spec = self.spec(armed=True, only=['M1'], tier='case-mdma0')
            fake = self.fake(regs=regs)
            e = self.stop(self.session(fake, spec, name='b%x' % min(regs)))
            self.assertIn('refused, nothing written', str(e))
            self.assertEqual(fake.writes, [], regs)

    def test_unarmed_only_m0(self):
        spec = self.spec(armed=False, tier='case-mdma0')
        self.assertEqual([c['name'] for c in spec['cases']], ['M0'])
        fake = self.fake()
        self.session(fake, spec).run()
        self.assertEqual(fake.writes, [])

    def test_an_unarmed_fill_is_refused(self):
        p = write(self.d, 't.case', 'tier case-mdma0\ntimer 6\ncase X\n'
                  '  fill MSRC 4 1 1\nend\n')
        spec = self.spec(path=p, tier='case-mdma0')
        fake = self.fake()
        e = self.stop(self.session(fake, spec, flags=0))
        self.assertIn('not armed', str(e))
        self.assertEqual(fake.writes, [])
        self.assertNotIn(sweep.MDMA_SRC, fake.regs)

    def test_the_dry_run_prints_and_opens_nothing(self):
        code, out, err = self.run_unit(pass_='case-mdma0', dry_run=True, owners_go='case-mdma0')
        self.assertEqual(code, 0, err)
        self.assertIn('no device was opened', out)
        self.assertIn('%-22s keep clear 7601f000 keep set 89fe0000' % 'DMA16_ADDRSTART', out)
        runs = [x for x in out.splitlines() if x[:5].strip().isdigit() and ' run ' in x]
        self.assertEqual(len(runs), 12)
        code, out, err = self.run_unit(pass_='case-mdma0', owners_go='case-coretimer')
        self.assertEqual(code, 2)
        code, out, err = self.run_unit(pass_='case-mdma0', cases='M1')
        self.assertEqual(code, 2)

    @unittest.skipUnless(os.environ.get('BFIN_GNU_BIN') and os.environ.get('EMU_XY'),
                         'needs BFIN_GNU_BIN and EMU_XY')
    def test_the_case_routine_in_emu_xy(self):
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertTrue(sweep.selftest_cases('case-mdma0'), out.getvalue())


SEC_SAVES = ''.join('  save %s\n' % r for r in (
    'TMR_CFG', 'TMR_PER', 'TMR_WID', 'TMR_DLY', 'DATA_IMSK', 'STAT_IMSK', 'STOP_CFG',
    'SEC0_SCTL18'))


class Sec(SessionCase):
    """SEC0's tier, case-sec: source 18 only, never to the core, the fault interface or the
    error path; RAISE and END with 18 only; the other tiers unchanged."""

    spec = CaseSecondSet.spec
    session = CaseSecondSet.session
    rows = CasePass.rows
    unit_args = CasePass.unit_args
    run_unit = CasePass.run_unit

    def fake(self, **kw):
        return CaseSecondSet.fake(self, tier='case-sec', **kw)

    def refusedS(self, body, text):
        p = write(self.d, 't.case', 'tier case-sec\ntimer 7\ncase X\n' + SEC_SAVES + body +
                  'end\n')
        with self.assertRaises(sweep.CaseError) as cm:
            sweep.compile_cases('case-sec', path=p)
        self.assertIn(text, str(cm.exception))

    def test_the_cases_compile(self):
        cases, data = sweep.compile_cases('case-sec')
        self.assertEqual([c['name'] for c in cases], ['S0', 'S1', 'S2', 'S3', 'S4', 'S5'])
        self.assertFalse(cases[0]['writes'])
        self.assertTrue(all(c['writes'] for c in cases[1:]))
        self.assertIn('case-sec', sweep.PASSES)
        self.assertEqual(hashlib.sha256(data).hexdigest()[:16], SEC_PLAN)

    def test_the_list(self):
        allow = {name: (a, clear, keep, kind) for a, name, clear, keep, kind, *_ in
                 sweep.case_allow('case-sec')}
        sec = {n: v for n, v in allow.items() if 0x20004000 <= v[0] < 0x20005000}
        self.assertEqual(sorted(sec), ['SEC0_END', 'SEC0_RAISE', 'SEC0_SCTL18',
                                       'SEC0_SSTAT18'])
        # IEN, FEN, ERREN, CTG, LOCK and the reserved bits always clear
        self.assertEqual(sec['SEC0_SCTL18'][1], 0xFFF000F3)
        self.assertEqual(sec['SEC0_SCTL18'][3], sweep.KIND_STATE)
        self.assertEqual(sec['SEC0_SSTAT18'][1], 0xFFFFFCFD)
        self.assertEqual(sec['SEC0_SSTAT18'][3], sweep.KIND_W1C)
        for n in ('SEC0_RAISE', 'SEC0_END'):
            self.assertEqual((sec[n][1] | sec[n][2], sec[n][2]), (0xFFFFFFFF, 18), n)
            self.assertEqual(sec[n][3], sweep.KIND_ACTION, n)
        # the timer's rows are case-timer2's
        t2 = {n: v[1:] for n, v in
              ((name, (a, clear, keep)) for a, name, clear, keep, *_ in
               sweep.case_allow('case-timer2'))}
        for n, v in t2.items():
            self.assertEqual(allow[n][1:3], v, n)
        # restore order: SCTL18 put back (the source off) before its status is acknowledged
        order = [name for _, name, *_ in sweep.case_allow('case-sec')]
        self.assertLess(order.index('SEC0_SSTAT18'), order.index('SEC0_SCTL18'))
        for t in ('case-timer', 'case-timer2', 'case-timer6', 'case-coretimer'):
            w = os.path.join(self.d, 'w.tsv')
            with open(os.path.join(sweep.HERE, 'writes.tsv')) as f:
                text = f.read()
            with open(w, 'w') as f:
                f.write(text + '20004890\t20004893\tmaster\tcase\t%s\tfffffff3\tx\t-\n' % t)
            with self.assertRaises(SystemExit) as cm:
                sweep.case_allow(t, writes_path=w)
            self.assertIn('touches a deny row', str(cm.exception))

    def test_the_compiler_refusals(self):
        r = self.refusedS
        r('  wr SEC0_RAISE 77\n', 'sets kept-clear bits')
        r('  wr SEC0_RAISE 3\n', 'sets kept-clear bits')
        r('  wr SEC0_END 0x4d\n', 'sets kept-clear bits')
        r('  wr SEC0_SCTL18 0x5\n', 'sets kept-clear bits 00000001')       # IEN
        r('  wr SEC0_SCTL18 0x6\n', 'sets kept-clear bits 00000002')       # FEN
        r('  wr SEC0_SCTL18 0x14\n', 'sets kept-clear bits 00000010')      # ERREN
        r('  wr SEC0_SCTL18 0x01000004\n', 'sets kept-clear bits 01000000')  # CTG
        r('  wr SEC0_SCTL18 0x80000004\n', 'sets kept-clear bits 80000000')  # LOCK
        r('  wr SEC0_SSTAT18 0x10000\n', 'sets kept-clear bits')
        for reg in ('SEC0_GCTL', 'SEC0_FCTL', 'SEC0_SCTL3', 'SEC0_SCTL48', 'SEC0_SCTL77',
                    'SEC0_SCTL17', 'SEC0_SSTAT77'):
            r('  wr %s 0\n' % reg, "not in writes.tsv's case-sec rows")
        r('  wr 0x20004400 1\n', "not in writes.tsv's case-sec rows")     # CCTL0
        r('  wr 0x2000441c 18\n', "not in writes.tsv's case-sec rows")    # CSID0: no ack
        r('  fill 0x89fe0000 1 0 0\n', 'no scratch window')

    def test_armed_every_case_runs_and_is_put_back(self):
        spec = self.spec(armed=True, tier='case-sec')
        fake = self.fake()
        before = dict(fake.regs)
        out = self.session(fake, spec, name='s').run()
        allow = {a for a, *_ in spec['allow']}
        self.assertTrue(fake.writes)
        self.assertTrue(all(a in allow for a, _ in fake.writes))
        self.assertEqual({v for a, v in fake.writes if a in (0x20004008, 0x2000400C)}, {18})
        for a, name, clear, keep, kind, *_ in spec['allow']:
            if kind == sweep.KIND_STATE:
                self.assertEqual(fake.regs.get(a, 0), before.get(a, 0), name)
        self.assertEqual(fake.regs.get(0x20004894, 0) & 0x302, 0)
        for a in (0x20004818, 0x20004980, 0x20004A68, 0x20004A70, 0x20004000, 0x20004400,
                  0x20004010):
            self.assertEqual(fake.regs.get(a, 0), before.get(a, 0), hex(a))
        _, rows = sweep.case_file_rows(out)
        ends = {r[0]: r[4] for r in rows if r[1] == 'end'}
        self.assertEqual(set(ends.values()), {'done'}, ends)

    def test_source_18_in_use_or_the_fault_path_on_refuses_before_any_write(self):
        for k, regs in enumerate(({0x20004890: 0x4}, {0x20004894: 0x100},
                                  {0x20004894: 0x200}, {0x20004010: 0x1})):
            spec = self.spec(armed=True, only=['S1'], tier='case-sec')
            fake = self.fake(regs=regs)
            e = self.stop(self.session(fake, spec, name='b%d' % k))
            self.assertIn('refused, nothing written', str(e))
            self.assertEqual(fake.writes, [], regs)

    def test_unarmed_only_s0(self):
        spec = self.spec(armed=False, tier='case-sec')
        self.assertEqual([c['name'] for c in spec['cases']], ['S0'])
        fake = self.fake()
        self.session(fake, spec).run()
        self.assertEqual(fake.writes, [])

    def test_the_dry_run_prints_and_opens_nothing(self):
        code, out, err = self.run_unit(pass_='case-sec', dry_run=True, owners_go='case-sec')
        self.assertEqual(code, 0, err)
        self.assertIn('no device was opened', out)
        self.assertIn('%-22s keep clear fff000f3 keep set 00000000' % 'SEC0_SCTL18', out)
        self.assertIn('SEC0_FCTL & ffffffff reads 0', out)
        runs = [x for x in out.splitlines() if x[:5].strip().isdigit() and ' run ' in x]
        self.assertEqual(len(runs), 6)
        code, out, err = self.run_unit(pass_='case-sec', owners_go='case-mdma0')
        self.assertEqual(code, 2)

    @unittest.skipUnless(os.environ.get('BFIN_GNU_BIN') and os.environ.get('EMU_XY'),
                         'needs BFIN_GNU_BIN and EMU_XY')
    def test_the_case_routine_in_emu_xy(self):
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertTrue(sweep.selftest_cases('case-sec'), out.getvalue())


class StagePass(SessionCase):
    """The boot stage's read pass (unit --stage bootloader) against a stand-in held mode."""

    def spec(self, core='master'):
        return sweep.stage_spec('bootloader', core)

    def session(self, fake, spec, name='s', state='approved'):
        return sweep.StageSession(sweep.ChannelLink(fake), spec, os.path.join(self.d, name),
                                  os.path.join(self.d, name + '.tsv'),
                                  sweep.stage_meta(spec), say=self.said.append,
                                  hl_state=None if state is None else lambda: state)

    def log(self, name='s'):
        with open(os.path.join(self.d, name, 'session.json')) as f:
            return json.load(f)

    def refused_list(self, rows, text):
        p = write(self.d, 'st.tsv', 'core\taddr\tname\twhy\n' + rows)
        with self.assertRaises(SystemExit) as cm:
            sweep.stage_regs(p)
        self.assertIn(text, str(cm.exception))

    def test_the_list(self):
        regs = sweep.stage_regs()
        self.assertEqual(len(regs['master']), 173)
        self.assertEqual(len(regs['slave']), 106)
        for core in ('master', 'slave'):
            for a, _, _ in regs[core]:
                self.assertFalse(0x20055000 <= a < 0x20059000, 'an SPI')
                self.assertFalse(0x20075000 <= a < 0x20076000, 'the OTP')
        self.refused_list('master\t20043114\tTIMER0 +114\ttest\n', 'did not read ok')  # exc2e
        self.refused_list('master\t2005501c\tSPI0\ttest\n', 'SPI0, SPI1 and SPI2 is never read')
        self.refused_list('master\t20075000\tOTP\ttest\n', 'the OTP is never read')
        self.refused_list('master\t20000002\tx\ttest\n', 'not a word')
        self.refused_list('master\t40000000\tflash\ttest\n', 'not a word')
        self.refused_list('master\t20000004\ta\tt\nmaster\t20000004\tb\tt\n', 'listed twice')
        self.refused_list('psoc\t20000004\ta\tt\n', 'no core')

    def test_the_requests(self):
        m = self.spec()['reqs']
        self.assertEqual(m[0][1], bytes([sweep.DEV_PING]))
        self.assertTrue(all(p[0] == sweep.DEV_READ and 1 <= p[5] <= 60 for _, p, _ in m[1:]))
        spu = [x for x in m if x[2] and x[2][0] == 0x20005A00][0]
        self.assertEqual(len(spu[2]), 60)                       # 78 words: 60, then 18
        self.assertEqual(sum(len(x[2]) for x in m), 173)
        s = self.spec('slave')['reqs']
        self.assertTrue(all(p[0] == sweep.DEV_SREAD and len(p) == 5 for _, p, _ in s[1:]))
        self.assertEqual(len(s), 107)

    def test_a_whole_session(self):
        for core in ('master', 'slave'):
            spec = self.spec(core)
            fake = sweep.FakeBootloader(regs={0x20000004: 0x2101}, sregs={0x20000004: 0x2201})
            out = self.session(fake, spec, name=core).run()
            hdr, rows = sweep.read_records(out)
            self.assertEqual((hdr['pass'], hdr['core'], hdr['point']),
                             ('stage-bootloader', core, 'bootloader-held'))
            self.assertEqual(rows[(0x20000004, 32, 'r')][:2],
                             ('ok', '00002101' if core == 'master' else '00002201'))
            self.assertEqual(len(rows), len(spec['regs']))
            self.assertEqual({r[0] for r in rows.values()}, {'ok'})
            self.assertEqual({p[0] for p in fake.reqs},
                             {0, 1 if core == 'master' else 20}, 'nothing but PING and reads')

    def test_the_host_link_session_must_be_approved(self):
        for state in ('none', 'pending', 'approved, no hold', 'refused'):
            fake = sweep.FakeBootloader()
            e = self.stop(self.session(fake, self.spec(), name=state.replace(' ', '')
                                       .replace(',', ''), state=state))
            self.assertIn('the host link\'s session is "%s"' % state, str(e))
            self.assertEqual(fake.reqs, [], 'nothing sent')
        self.session(sweep.FakeBootloader(), self.spec(), name='t', state='trusted').run()

    def test_ping_must_be_the_bootloaders(self):
        e = self.stop(self.session(sweep.FakeMonitor(), self.spec(), name='mon'))
        self.assertIn('the test OS\'s monitor', str(e))
        fake = sweep.FakeBootloader(dev_mode=False)
        e = self.stop(self.session(fake, self.spec(), name='off'))
        self.assertIn('is Developer mode on', str(e))
        self.assertEqual(len(fake.reqs), 1)

    def test_not_approved_then_resume(self):
        spec = self.spec()
        fake = sweep.FakeBootloader(approved=False)
        e = self.stop(self.session(fake, spec))
        self.assertIn('not approved', str(e))
        self.assertEqual(len(fake.reqs), 2)
        fake.approved = True
        self.session(fake, spec).run(resume=True)
        self.assertEqual(set(self.log()['state'].values()), {'done'})

    def test_a_word_that_stops_the_unit_then_resume(self):
        spec = self.spec()
        fake = sweep.FakeBootloader(hang={0x20002014})
        s = self.session(fake, spec)
        e = self.stop(s)
        self.assertEqual(e.code, 3)
        self.assertIn('THE UNIT DID NOT ANSWER read 20002014', str(e))
        e = self.stop(self.session(fake, spec), resume=False)       # a session is there
        self.assertIn('--resume', str(e))
        fresh = sweep.FakeBootloader()                               # after the power switch
        out = self.session(fresh, spec).run(resume=True)
        _, rows = sweep.read_records(out)
        for a in (0x20002000, 0x20002008, 0x2000200C, 0x20002014):
            self.assertEqual(rows[(a, 32, 'r')][0], 'hang' if a == 0x20002014 else 'ok', hex(a))
        sent = [struct.unpack_from('<I', p, 1)[0] for p in fresh.reqs if p[0] == 1]
        self.assertNotIn(0x20002014, sent, 'never sent again')
        self.assertIn(0x20004000, sent, 'the rest carried on')
        self.assertNotIn(0x1FC00000, sent, 'done requests are not sent again')

    def test_a_request_the_host_lost_is_left_out(self):
        spec = self.spec()
        os.makedirs(os.path.join(self.d, 's'))
        log = {'plan': spec['plan_hash'], 'state': {'1': 'done', '2': 'sent'},
               'values': {'1fc00000': ['ok', 0x11800000]}, 'events': []}
        with open(os.path.join(self.d, 's', 'session.json'), 'w') as f:
            json.dump(log, f)
        fake = sweep.FakeBootloader()
        out = self.session(fake, spec).run(resume=True)
        _, rows = sweep.read_records(out)
        self.assertEqual(rows[(0x1FC00000, 32, 'r')][:2], ('ok', '11800000'))
        lost = spec['reqs'][2][2]
        self.assertTrue(all(rows[(a, 32, 'r')][0] == 'hang' for a in lost))
        self.assertNotIn(spec['reqs'][2][1], fake.reqs)
        self.assertTrue(any('never answered: left out' in x for x in self.said))

    def test_the_guard(self):
        s = self.session(sweep.FakeBootloader(), self.spec())
        for p in (bytes([2]) + struct.pack('<II', 0x20000004, 0),          # WRITE
                  bytes([1]) + struct.pack('<IB', 0x20055000, 1),          # a READ not planned
                  bytes([22]) + struct.pack('<I', 0),                       # a hand-over
                  bytes([sweep.MON_RUN]) + struct.pack('<III', 0, 0, 0)):
            with self.assertRaises(sweep.Stop):
                s.guard(p)
        for _, p, _ in self.spec()['reqs']:
            s.guard(p)

    def test_the_slave_word_of_a_failed_bridge(self):
        spec = self.spec('slave')
        out = self.session(sweep.FakeBootloader(hang={0x20000004}), spec, name='sl').run()
        _, rows = sweep.read_records(out)
        self.assertEqual(rows[(0x20000004, 32, 'r')], ('ok', 'ffffffff', ['bridge-failed?']))

    def stage_args(self, **kw):
        a = dict(stage='bootloader', core='master', session=os.path.join(self.d, 'u'), out=None,
                 dry_run=False, port=None, resume=False, unit_label=None, bootloader=None)
        a.update(kw)
        return argparse.Namespace(**a)

    def test_the_dry_run_opens_nothing(self):
        def refuse(*a, **k):
            raise AssertionError('a device was opened')
        saved = sweep.UnitLink
        sweep.UnitLink = refuse
        try:
            for core, n in (('master', 42), ('slave', 107)):
                out = io.StringIO()
                with contextlib.redirect_stdout(out):
                    code = sweep.stage_unit(self.stage_args(dry_run=True, core=core))
                self.assertEqual(code, 0)
                self.assertIn('%d frames; no device was opened' % n, out.getvalue())
                self.assertIn('it writes nothing', out.getvalue())
            with self.assertRaises(AssertionError):
                with contextlib.redirect_stdout(io.StringIO()):
                    sweep.stage_unit(self.stage_args())
        finally:
            sweep.UnitLink = saved

    def test_hostlink_needs_waffle_boot(self):
        saved = os.environ.pop('WAFFLE_BOOT_DIR', None)
        try:
            with self.assertRaises(SystemExit) as cm:
                sweep.hostlink_mod()
            self.assertIn('WAFFLE_BOOT_DIR', str(cm.exception))
        finally:
            if saved is not None:
                os.environ['WAFFLE_BOOT_DIR'] = saved

    @unittest.skipUnless(os.environ.get('WAFFLE_BOOT_DIR'), 'needs WAFFLE_BOOT_DIR')
    def test_the_frames_are_waffle_boots(self):
        tm = sweep.testos_mon()
        self.assertEqual(tm.ID, sweep.MON_ID)
        hl = sweep.hostlink_mod()
        self.assertEqual((hl.ID, hl.SESSION), (sweep.HOSTLINK_ID, 1))
        self.assertEqual(hl.SESSIONS[2], 'approved')
        self.assertEqual(hl.SESSIONS[6], 'trusted')
        self.assertTrue(hasattr(tm, 'FdPort'))
        for _, p, _ in self.spec()['reqs'][:3]:
            self.assertEqual(tm.frame(p, 5), sweep.frame(p, 5))


class SessionLinks(unittest.TestCase):
    def test_replay_checks_each_request(self):
        a, b = bytes([0]), bytes([1, 0, 0, 0, 0x20, 1])
        link = sweep.ReplayLink([(a, b'\0MON1'), (b, None)])
        self.assertEqual(link.call(a, 1), b'\0MON1')
        with self.assertRaises(sweep.NoReply):
            link.call(b, 1)
        with self.assertRaises(sweep.Mismatch):
            sweep.ReplayLink([(a, b'\0')]).call(b, 1)
        with self.assertRaises(sweep.Mismatch):
            sweep.ReplayLink([]).call(a, 1)

    def test_dry_run_opens_nothing(self):
        def refuse(*a, **k):
            raise AssertionError('a device was opened')
        saved = sweep.UnitLink, sweep.testos_mon, sweep.built
        blocks = small_blocks()
        sweep.UnitLink = sweep.testos_mon = refuse
        sweep.built = lambda: (INFO, IMAGE, blocks, sweep.plan_bytes(blocks))
        args = argparse.Namespace(session=None, out=None, bootloader=None, testos=None,
                                  unit_label=None, dry_run=True, watch_hwerr=False,
                                  allow_fault_reset=False, first_block_only=False, port=None,
                                  resume=False, skip_hung=False, emu_records=None)
        out = io.StringIO()
        try:
            with contextlib.redirect_stdout(out):
                self.assertEqual(sweep.unit(args), 0)
        finally:
            sweep.UnitLink, sweep.testos_mon, sweep.built = saved
        lines = out.getvalue().splitlines()
        self.assertIn('no device was opened', lines[-1])
        frames = [x for x in lines if x[:5].strip().isdigit()]
        self.assertEqual(len([x for x in frames if ' run ' in x]), len(blocks))
        self.assertEqual(frames[0].split()[1], 'ping')

    def test_the_unit_link_needs_waffle_boot(self):
        saved = {k: os.environ.pop(k, None) for k in ('TESTOS_MON', 'WAFFLE_BOOT_DIR')}
        try:
            with self.assertRaises(SystemExit) as cm:
                sweep.testos_mon()
            self.assertIn('WAFFLE_BOOT_DIR', str(cm.exception))
        finally:
            for k, v in saved.items():
                if v is not None:
                    os.environ[k] = v

    @unittest.skipUnless(os.environ.get('WAFFLE_BOOT_DIR') or os.environ.get('TESTOS_MON'),
                         'WAFFLE_BOOT_DIR not set')
    def test_the_frames_are_testos_mons(self):
        # importing testos_mon.py opens nothing; its frames are this file's
        tm = sweep.testos_mon()
        for payload in (bytes([0]), bytes([1]) + struct.pack('<IB', sweep.RES_ADDR, 60),
                        bytes([3]) + struct.pack('<I', sweep.BASE) + bytes(range(240))):
            self.assertEqual(tm.frame(payload, 7), sweep.frame(payload, 7))
        self.assertEqual((tm.ID, tm.ROUTE, tm.LAST, tm.RUN), (sweep.MON_ID, sweep.ROUTE,
                                                              sweep.MON_LAST, sweep.MON_RUN))
        # the slave's requests and the bridge session's waits
        self.assertEqual((tm.BUS, tm.PEEK, tm.POKE, tm.SRUN, tm.RISE_US, tm.BUS_MAX),
                         (sweep.MON_BUS, sweep.S_PEEK, sweep.S_POKE, sweep.S_SRUN,
                          sweep.RISE_US, 248))
        self.assertEqual((tm.LOAD_START, tm.LOAD_END), (sweep.BASE, sweep.LOAD_END))
        p = tm.Prog()
        tm.immediate(p, tm.hdr(tm.PEEK, sweep.RES_ADDR))
        p.conf(0)
        self.assertEqual(bytes(p.code), sweep.bus_program([(sweep.S_PEEK, sweep.RES_ADDR, 0,
                                                            sweep.RISE_US)]))


if __name__ == '__main__':
    unittest.main()
