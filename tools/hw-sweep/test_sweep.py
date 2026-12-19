#!/usr/bin/env python3
"""test_sweep.py: tests of sweep.py with small made-up files: the write table's checker, the read
classes, the plan's segments, the frames, the records' expansion, the comparison with its known
list, and the session driver against a stand-in monitor (FakeMonitor). Nothing here needs a
toolchain, an emulator or a unit; with WAFFLE_BOOT_DIR set, one test imports testos_mon.py.

    python3 -I tools/hw-sweep/test_sweep.py
"""
import argparse
import contextlib
import io
import os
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

    def test_the_committed_known_list_parses(self):
        known = sweep.read_known(os.path.join(HERE, 'known.tsv'))
        self.assertTrue(known)
        for addrs, w, kind, _, reason, removes in known:
            self.assertIn(kind, ('value', 'live', 'fault', 'reset value', 'chain value',
                                 'coverage', 'missing'))
            self.assertTrue(reason and removes, '%08x has a reason and a removal' % addrs[0])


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


if __name__ == '__main__':
    unittest.main()
