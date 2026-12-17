"""The timing suite's benchmarks: one row per measurement, each naming the timing rule it checks.

Each benchmark is a kernel and a control. Both run the same hardware loop (LC1, `iters` times, count in P4,
which the setup must not change) over `k` copies of a pattern; the kernel's pattern has the effect, the control's does not (or is
empty). The figure is the difference per pattern:

    delta = (kernel cycles - control cycles) / (iters * k)

`prm` is the delta the PRM's figure predicts (None where the PRM gives no number), and `issue` the
issue cycles inside that delta, so that the rule's own figure ("cycles beyond one") is
delta - issue. `place` is where the code runs: "l1" (L1 instruction SRAM, copied there), "l2"
(copied into L2) or "ddr" (in place, in the uploaded image).

Registers on entry to every pattern (COMMON below): P0 and P1 point into L1 data block A, I0 into
block A and I1 into block B, M0-M3 = 0, R0 = 0, R1 = 3, R2 = 5, R3 = 7, R4 = 9, R5 = 11, R6 = 13,
P5 = 0, A0 = A1 = 0. The template uses B3, LC1 and the local labels 8 and 9; patterns use
labels 1-7 and leave B3, I3, L3 and LC1 alone.

PRM: ADSP-BF7xx Blackfin+ Processor Programming Reference rev 1.0, page numbers its own.
"""

# Memory used by the suite (the harness saves and restores each area; layout.inc).
DATA_A = 0x11800000   # L1 data block A (the lower 16 KB is never cache)
DATA_B = 0x11900000   # L1 data block B
SCRATCH = 0x11B00000  # L1 scratch; the kernels' stack tops it
L1CODE = 0x11A0C000   # L1 instruction SRAM, the kernels' run address
L2DATA = 0x08020000
L2CODE = 0x08021000
ROM = 0x04000000
GPIO_A = 0x20040000   # PORTA (HRM ch. 20): DATA +0x0c, DATA_SET +0x10
TPERIOD = 0x1FC03004  # core timer period (PRM ch. 9), saved and restored

COMMON = """
	LDI P0, {a100}
	LDI P1, {a200}
	LDI I0, {a400}
	LDI I1, {b400}
	M0 = 0; M1 = 0; M2 = 0; M3 = 0;
	L0 = 0; L1 = 0; L2 = 0;
	R0 = 0; R1 = 3; R2 = 5; R3 = 7; R4 = 9; R5 = 11; R6 = 13; R7 = 0;
	P5 = 0;
	A0 = 0; A1 = 0;
""".format(a100=hex(DATA_A + 0x100), a200=hex(DATA_A + 0x200), a400=hex(DATA_A + 0x400),
           b400=hex(DATA_B + 0x400))

BENCHES = []


def B(name, rule, body, ctrl='', setup='', k=8, iters=32, reps=5, place='l1', prm=None,
      issue=0, flags=0, flush=None, note='', kpre='', teardown='', extra=''):
    """`kpre`: the kernel's alone, before COMMON (it may use any register); `teardown`: both,
    after the count (R0 is kept); `extra`: code after the kernel's RTS (handlers); `{n}` in any
    of them names this kernel or control."""
    BENCHES.append(dict(name=name, rule=rule, body=body, ctrl=ctrl, setup=setup, k=k,
                        iters=iters, reps=reps, place=place, prm=prm, issue=issue, flags=flags,
                        flush=flush, note=note, kpre=kpre, teardown=teardown, extra=extra))


def nops(n):
    return 'NOP; ' * n


# ---- 1. Classes and base costs -------------------------------------------------------------
B('nop', 'B-ONE', 'NOP;', prm=1, issue=1, note='one NOP')
B('alu', 'B-ONE', 'R0 = R1 + R2;', prm=1, issue=1)
B('shift', 'B-ONE', 'R0 = R1 << 3;', prm=1, issue=1)
B('mac16', 'B-ONE', 'A0 = R1.L * R2.L;', prm=1, issue=1)
B('mult16', 'B-ONE', 'R0 = R1.L * R2.L;', prm=1, issue=1)
B('ldimm', 'B-ONE', 'R0 = 0x1234 (Z);', prm=1, issue=1)
B('load_l1', 'D-L1-SRAM', 'R0 = [P0];', prm=1, issue=1)
B('store_l1', 'D-L1-SRAM', '[P1] = R0;', prm=1, issue=1)
B('bundle', 'B-BUNDLE', 'R0 = R1 + R2 (NS) || R3 = [I0] || R4 = [I1];', prm=1, issue=1,
  note='ALU with two loads from blocks A and B')
B('pushpop1', 'B-ONE', '[--SP] = R0; R0 = [SP++];', prm=2, issue=2)
B('pushpop4', 'B-PUSHPOP-MULTI', '[--SP] = (R7:4); (R7:4) = [SP++];', prm=8, issue=2,
  note='4 registers each way: 4 + 4 cycles (p. 4-6)')
B('pushpop7', 'B-PUSHPOP-MULTI', '[--SP] = (R7:4, P5:3); (R7:4, P5:3) = [SP++];', prm=14,
  issue=2, setup='P3 = 0;')
B('link', 'B-LINKAGE', 'LINK 0; UNLINK;', issue=2)
B('link16', 'B-LINKAGE', 'LINK 16; UNLINK;', issue=2)
B('mult32', 'B-MAC32', 'R0 = R1 * R2;', issue=1, note='32 x 32 integer multiply')
B('mult32_chain', 'B-MAC32', 'R0 *= R1;', issue=1)
B('testset_l1', 'B-TESTSET', 'TESTSET (P1);', issue=1, setup='R0 = 0; [P1] = R0;',
  note='TESTSET on L1 data; the word is left set after the first')
B('testset_l2', 'B-TESTSET', 'TESTSET (P2);', issue=1,
  setup='LDI P2, {:#x}\n\tR0 = 0; [P2] = R0;'.format(L2DATA + 0x40))
B('testset_ddr', 'B-TESTSET', 'TESTSET (P2);', issue=1,
  setup='LDA P2, _ddr_buf\n\tR0 = 0; [P2] = R0;')
B('divs', 'B-ONE', 'DIVQ (R0, R1);', prm=1, issue=1)

# ---- 2. Hazards ----------------------------------------------------------------------------
for d in range(0, 4):
    gap = nops(d)
    B(f'load_use_alu_d{d}', 'H-LOAD-USE', f'R0 = [P0]; {gap}R1 = R0 + R2;',
      f'R0 = [P0]; {gap}R1 = R3 + R2;', note=f'load, {d} instructions, ALU use')
for d in range(0, 3):
    gap = nops(d)
    B(f'load_use_mac_d{d}', 'H-LOAD-USE', f'R0 = [P0]; {gap}A0 = R0.L * R2.L;',
      f'R0 = [P0]; {gap}A0 = R3.L * R2.L;')
B('load_use_store', 'H-LOAD-USE', 'R0 = [P0]; [P1] = R0;', 'R0 = [P0]; [P1] = R3;')
B('load_use_alu_16', 'H-LOAD-USE', 'R0 = W[P0] (Z); R1 = R0 + R2;',
  'R0 = W[P0] (Z); R1 = R3 + R2;')
B('load_use_alu_blockb', 'H-LOAD-USE', 'R0 = [I1]; R1 = R0 + R2;', 'R0 = [I1]; R1 = R3 + R2;')
for d in range(0, 5):
    gap = nops(d)
    B(f'load_dag_d{d}', 'H-LOAD-DAG', f'P2 = [P0]; {gap}R0 = [P2];', f'P2 = [P0]; {gap}R0 = [P1];',
      setup='[P0] = P1;', note=f'pointer load, {d} instructions, load through it')
for d in range(0, 5):
    gap = nops(d)
    B(f'dag_raw_p_d{d}', 'H-DAG-RAW', f'P2 = R6; {gap}R0 = [P2];', f'P2 = R6; {gap}R0 = [P1];',
      setup='R6 = P1;')
B('dag_raw_i', 'H-DAG-RAW', 'I2 = R6; R0 = [I2];', 'I2 = R6; R0 = [I0];', setup='R6 = P1;')
B('dag_raw_m', 'H-DAG-RAW', 'M2 = R0; R1 = [I0 ++ M2];', 'M2 = R0; R1 = [I0 ++ M1];')
B('dag_dag', 'H-DAG-DAG', 'P2 = P1 + P5; R0 = [P2];', 'P2 = P1 + P5; R0 = [P1];')
B('dag_dag_i', 'H-DAG-DAG', 'I2 += M0; R0 = [I2];', 'I2 += M0; R0 = [I0];', setup='I2 = P1;')
B('dag_data', 'H-DAG-DATA', 'P2 += 4; R0 = P2;', 'P2 += 4; R0 = P5;', setup='P2 = P1;')
B('compute_raw_alu', 'H-COMPUTE-RAW', 'R0 = R1 + R2; R3 = R0 + R2;', 'R0 = R1 + R2; R3 = R4 + R2;')
B('compute_raw_mac', 'H-COMPUTE-RAW', 'R0 = R1 + R2; A0 = R0.L * R2.L;',
  'R0 = R1 + R2; A0 = R4.L * R2.L;')
B('compute_raw_shift', 'H-COMPUTE-RAW', 'R0 = R1 << 2; R3 = R0 >> 1;', 'R0 = R1 << 2; R3 = R4 >> 1;')
B('mac_result_alu', 'H-MAC-RESULT', 'R0 = R1.L * R2.L; R3 = R0 + R2;',
  'R0 = R1.L * R2.L; R3 = R4 + R2;')
B('mac_result_mac', 'H-MAC-RESULT', 'R0 = R1.L * R2.L; R3 = R0.L * R2.L;',
  'R0 = R1.L * R2.L; R3 = R4.L * R2.L;')
B('mult32_result', 'H-MAC-RESULT', 'R0 = R1 * R2; R3 = R0 + R2;', 'R0 = R1 * R2; R3 = R4 + R2;')
B('acc_read', 'H-ACC-RESULT', 'A0 += R1.L * R2.L; R3.L = A0;', 'A0 += R1.L * R2.L; R3.H = A1;')
B('acc_chain', 'H-ACC-RESULT', 'A0 += R1.L * R2.L; A0 += R1.L * R2.L;',
  'A0 += R1.L * R2.L; A1 += R1.L * R2.L;')
B('cc_branch', 'H-CC-BRANCH', 'CC = R0 == R1; IF CC JUMP 1f; 1: R4 = R4;',
  'CC = R0 == R1; R4 = R4; IF CC JUMP 1f; 1:', note='compare, not-taken branch, back to back')
B('cc_branch_t', 'H-CC-BRANCH', 'CC = R0 == R0; IF CC JUMP 1f (BP); 1: R4 = R4;',
  'CC = R0 == R0; R4 = R4; IF CC JUMP 1f (BP); 1:', note='compare, taken (bp) branch')
B('sysreg_astat', 'H-SYSREG', 'ASTAT = R0; R1 = ASTAT;', 'ASTAT = R0; R1 = R2;',
  setup='R0 = ASTAT;')
B('sysreg_rets', 'H-SYSREG', 'RETS = R6; R1 = RETS;', 'RETS = R6; R1 = R2;', setup='R6 = RETS;',
  note='RETS restored by the template before RTS')
B('csync', 'H-CSYNC', 'CSYNC;', issue=1)
B('csync_after_load', 'H-CSYNC', 'R0 = [P0]; CSYNC;', 'R0 = [P0]; NOP;')
B('csync_after_store', 'H-CSYNC', '[P1] = R0; CSYNC;', '[P1] = R0; NOP;')
B('ssync', 'H-SSYNC', 'SSYNC;', issue=1)
B('ssync_after_store', 'H-SSYNC', '[P1] = R0; SSYNC;', '[P1] = R0; NOP;')
B('ssync_after_mmr_write', 'H-SSYNC', '[P2] = R0; SSYNC;', '[P2] = R0; NOP;',
  setup='LDI P2, {:#x}\n\tR0 = 0;'.format(GPIO_A + 0x10), note='PORTA_DATA_SET = 0, then SSYNC')
B('mmr_core_read', 'H-MMR-CORE', 'R0 = [P2];', 'R0 = [P0];', setup='LDI P2, 0x1fc00004',
  prm=0, note='L1DM_DCTL read against an L1 read')
B('mmr_core_order', 'H-MMR-CORE-ORDER', '[P2] = R6; R0 = [P2];', '[P2] = R6; R0 = [P0];',
  setup='LDI P2, {:#x}\n\tR6 = [P2];'.format(TPERIOD), note='TPERIOD written, then read')
B('mmr_sys_read_port', 'H-MMR-SYS-READ', 'R0 = [P2];', 'R0 = [P0];',
  setup='LDI P2, {:#x}'.format(GPIO_A + 0x0c), note='PORTA_DATA')
B('mmr_sys_read_use', 'H-MMR-SYS-READ', 'R0 = [P2]; R1 = R0 + R2;', 'R0 = [P0]; R1 = R0 + R2;',
  setup='LDI P2, {:#x}'.format(GPIO_A + 0x0c))
B('mmr_sys_write', 'H-MMR-SYS-WRITE', '[P2] = R0;', '[P1] = R0;',
  setup='LDI P2, {:#x}\n\tR0 = 0;'.format(GPIO_A + 0x10), note='PORTA_DATA_SET = 0')
B('mmr_sys_write_burst', 'H-MMR-SYS-WRITE', '[P2] = R0;', '[P1] = R0;', k=32, iters=8,
  setup='LDI P2, {:#x}\n\tR0 = 0;'.format(GPIO_A + 0x10), note='32 in a row')

# ---- 3. Branches and loops -----------------------------------------------------------------
B('br_nt_ok', 'BR-COND-NT-OK', 'IF CC JUMP 1f; 1:', setup='CC = R0 == R1;', prm=1, issue=1)
B('br_nt_miss', 'BR-COND-NT-MISS', 'IF CC JUMP 1f (BP); 1:', setup='CC = R0 == R1;', prm=9,
  issue=1)
B('br_t_ok', 'BR-COND-T-OK', 'IF CC JUMP 1f (BP); 1:', setup='CC = R0 == R0;', prm=5, issue=1)
B('br_t_miss', 'BR-COND-T-MISS', 'IF CC JUMP 1f; 1:', setup='CC = R0 == R0;', prm=9, issue=1)
B('br_alt', 'BR-DYNAMIC', 'CC = !CC; IF CC JUMP 1f; 1:', 'CC = !CC;', setup='CC = R0 == R1;',
  note='a branch alternating taken and not taken (no bp)')
B('jump_s', 'BR-UNCOND', 'JUMP.S 1f; 1:', prm=5, issue=1)
B('jump_l', 'BR-UNCOND', 'JUMP.L 1f; 1:', prm=5, issue=1)
B('call_next', 'BR-UNCOND', 'CALL 1f; 1:', prm=5, issue=1, note='CALL to the next instruction')
B('call_rts', 'BR-RTS', 'CALL _ret_{n};', prm=10, issue=2,
  note='CALL to an RTS and back: CALL + RTS')
B('call_p_rts', 'BR-INDIRECT', 'CALL (P2);', prm=10, issue=2, setup='LDA P2, _ret_{n}',
  note='CALL (P2) to an RTS and back')
B('jump_pc_p', 'BR-INDIRECT', 'JUMP (PC + P2); 1:', prm=5, issue=1, setup='P2 = 2;',
  note='JUMP (PC + P2) to the next instruction')
B('call_pc_p', 'BR-INDIRECT', 'CALL (PC + P2); 1:', prm=5, issue=1, setup='P2 = 2;')
B('lc0_write', 'LOOP-REG-LC', 'LC0 = R0;', prm=11, issue=1, setup='R0 = 0;')
B('lt0_write_idle', 'LOOP-REG-LTLB-IDLE', 'LT0 = R6;', prm=1, issue=1,
  setup='LC0 = R0; R6 = LT0;', note='LC0 zero')
B('lb0_write_idle', 'LOOP-REG-LTLB-IDLE', 'LB0 = R6;', prm=1, issue=1,
  setup='LC0 = R0; R6 = LB0;')
B('lt1_write_active', 'LOOP-REG-LTLB-ACTIVE', 'LT1 = R6;', prm=11, issue=1,
  setup='LDA R6, 8f', note='LT1 rewritten with its own value inside the LC1 loop')
B('inner_loop1', 'LOOP-SETUP', 'LSETUP (1f, 2f) LC0 = P2; 1: NOP; 2: NOP;', nops(2), k=4,
  setup='P2 = 1;', note='LSETUP, one trip of two NOPs, exit')
B('inner_loop8', 'LOOP-BACK', 'LSETUP (1f, 2f) LC0 = P2; 1: NOP; 2: NOP;', nops(16), k=2,
  setup='P2 = 8;', note='LSETUP, eight trips, seven loop-backs, exit')
B('inner_loop8_gap', 'LOOP-FIRST-SOFF', 'LSETUP (1f, 2f) LC0 = P2; NOP; 1: NOP; 2: NOP;',
  nops(17), k=2, setup='P2 = 8;', note='loop top not the next instruction')
B('inner_loop1x4', 'LOOP-BACK', 'LSETUP (1f, 2f) LC0 = P2; 1: NOP; 2: NOP;', nops(8), k=2,
  setup='P2 = 4;')

# ---- 4. Fetch ------------------------------------------------------------------------------
B('fetch_l2_nops', 'MEM-L2-READ', nops(1), k=64, iters=8, place='l2', prm=1, issue=1,
  note='straight-line NOPs from L2 (64 per trip; the loop buffer cannot hold them)')
B('fetch_ddr_nops', 'MEM-DDR-READ', nops(1), k=64, iters=8, place='ddr', prm=1, issue=1,
  flags=2, note='straight-line NOPs from DDR, the instruction range flushed before each run')
B('fetch_ddr_nops_warm', 'F-ICACHE-HIT', nops(1), k=64, iters=8, place='ddr', prm=1, issue=1,
  note='the same, the cache (if on) warm')
B('fetch_l2_loop4', 'F-LOOP-BUFFER', nops(3), k=1, iters=64, place='l2', prm=3, issue=3,
  note='a loop of four instructions from L2')
B('fetch_l2_loop5', 'F-LOOP-BUFFER', nops(4), nops(3), k=1, iters=64, place='l2', prm=1,
  issue=1, note='five against four: the instruction a 4-deep buffer cannot hold')

# ---- 5. Data memory ------------------------------------------------------------------------
B('load_l2', 'MEM-L2-READ', 'R0 = [P2];', 'R0 = [P0];', setup='LDI P2, {:#x}'.format(L2DATA),
  note='the same L2 word again and again')
B('load_l2_use', 'MEM-L2-READ', 'R0 = [P2]; R1 = R0 + R2;', 'R0 = [P0]; R1 = R0 + R2;',
  setup='LDI P2, {:#x}'.format(L2DATA))
B('load_l2_stream', 'MEM-BURST-BEAT', 'R0 = [P2++];', 'R0 = [P0];', k=8, iters=64,
  setup='LDI P2, {:#x}'.format(L2DATA), note='consecutive L2 words, 2 KB')
B('load_rom', 'D-SYS-LOAD', 'R0 = [P2];', 'R0 = [P0];', setup='LDI P2, {:#x}'.format(ROM),
  note='the boot ROM, L2 side')
B('store_l2', 'D-WRITE-BUFFER', '[P2] = R0;', '[P1] = R0;', setup='LDI P2, {:#x}'.format(L2DATA))
B('store_l2_burst', 'D-WRITE-BUFFER', '[P2++] = R0;', '[P1] = R0;', k=32, iters=8,
  setup='LDI P2, {:#x}'.format(L2DATA), note='32 L2 stores in a row')
B('load_ddr_same', 'D-DCACHE-HIT', 'R0 = [P2];', 'R0 = [P0];', setup='LDA P2, _ddr_buf',
  note='one DDR word again and again: a hit if DDR is cached, else the DDR latency')
B('load_ddr_same_use', 'MEM-DDR-READ', 'R0 = [P2]; R1 = R0 + R2;', 'R0 = [P0]; R1 = R0 + R2;',
  setup='LDA P2, _ddr_buf')
B('load_ddr_line', 'D-DCACHE-MISS', 'R0 = [P2 ++ P3];', 'R0 = [P0];', k=8, iters=32,
  setup='LDA P2, _ddr_buf\n\tP3 = 32;', flags=1, flush=('_ddr_buf', 256),
  note='a new 32-byte line each load, 8 KB, flushed first')
B('load_ddr_line_seq', 'MEM-BURST-BEAT', 'R0 = [P2++];', 'R0 = [P0];', k=8, iters=32,
  setup='LDA P2, _ddr_buf', flags=1, flush=('_ddr_buf', 32),
  note='consecutive DDR words, 1 KB, flushed first: one fill per eight loads')
B('load_ddr_page', 'MEM-DDR-PAGE', 'R0 = [P2 ++ P3];', 'R0 = [P0];', k=8, iters=4,
  setup='LDA P2, _ddr_buf\n\tLDI P3, 2048', flags=1, flush=('_ddr_buf', 2048),
  note='stride 2 KB over 64 KB, flushed first')
B('load_ddr_page8k', 'MEM-DDR-PAGE', 'R0 = [P2 ++ P3];', 'R0 = [P0];', k=8, iters=1,
  setup='LDA P2, _ddr_buf\n\tLDI P3, 8192', flags=1, flush=('_ddr_buf', 2048),
  note='stride 8 KB over 64 KB, flushed first')
B('store_ddr', 'D-WRITE-BUFFER', '[P2] = R0;', '[P1] = R0;', setup='LDA P2, _ddr_buf')
B('store_ddr_burst', 'D-WRITE-BUFFER', '[P2++] = R0;', '[P1] = R0;', k=32, iters=8,
  setup='LDA P2, _ddr_buf', flags=1, flush=('_ddr_buf', 32), note='32 DDR stores in a row')
B('store_ddr_line', 'D-VICTIM', '[P2 ++ P3] = R0;', '[P1] = R0;', k=8, iters=32,
  setup='LDA P2, _ddr_buf\n\tP3 = 32;', flags=1, flush=('_ddr_buf', 256),
  note='a store to a new line each time, 8 KB')
B('subbank_same', 'D-SUBBANK', 'R1 = R4.L * R5.H (IS) || R3 = [I0] || R4 = [I2];',
  'R1 = R4.L * R5.H (IS) || R3 = [I0] || R4 = [I1];', setup='I2 = I0;\n\tI2 += 4;\n\tI2 += 4;',
  prm=1, note='p. 9-8: two loads of one sub-bank against blocks A and B')
B('load_scratch', 'D-L1-SRAM', 'R0 = [P2];', 'R0 = [P0];',
  setup='LDI P2, {:#x}'.format(SCRATCH + 0x100), prm=0)


# ---- Second session: cold L2, long cold fetch ------------------------------------------------
B('load_l2_cold', 'MEM-L2-READ', 'R0 = [P2 ++ P3];', 'R0 = [P0];', k=8, iters=16,
  setup='LDI P2, {:#x}\n\tP3 = 32;'.format(L2DATA), flags=1, flush=(hex(L2DATA), 128),
  note='a new L2 line each load, 4 KB, flushed first')
B('load_l2_cold_seq', 'MEM-BURST-BEAT', 'R0 = [P2++];', 'R0 = [P0];', k=8, iters=32,
  setup='LDI P2, {:#x}'.format(L2DATA), flags=1, flush=(hex(L2DATA), 32),
  note='consecutive L2 words, 1 KB, flushed first')
B('store_l2_line', 'D-WRITE-BUFFER', '[P2 ++ P3] = R0;', '[P1] = R0;', k=8, iters=16,
  setup='LDI P2, {:#x}\n\tP3 = 32;'.format(L2DATA), note='an L2 store to a new line each time')
B('fetch_l2_cold', 'MEM-L2-READ', nops(1), k=64, iters=1, place='l2', prm=1, issue=1, flags=2,
  note='64 NOPs from L2 once, the instruction range flushed first')
B('fetch_ddr_cold_long', 'MEM-DDR-READ', nops(1), k=512, iters=1, place='ddr', prm=1, issue=1,
  flags=2, note='512 NOPs (1 KB) from DDR once, flushed first')

# ---- Events: entry and return -----------------------------------------------------------------
EVT3, EVT14 = 0x1FC0200C, 0x1FC02038
B('raise14_rti', 'EVT-ENTRY', 'RAISE 14;', 'NOP;', k=1, iters=16,
  setup='LDI P2, {:#x}\n\tR6 = [P2];\n\tM3 = R6;\n\tLDA R6, _evh_{{n}}\n\t[P2] = R6;\n\tCSYNC;'
        '\n\tR6 = 0x4000 (Z);\n\tSTI R6;'.format(EVT14),
  teardown='CLI R6;\n\tLDI P2, {:#x}\n\tR6 = M3;\n\t[P2] = R6;\n\tM3 = 0;\n\tCSYNC;'.format(EVT14),
  extra='_evh_{n}:\tRTI;',
  note='RAISE 14 at IVG15, a handler that is only RTI: entry, RTI, return (EVT-ENTRY + BR-RTX)')
B('excpt_rtx', 'EVT-ENTRY', 'EXCPT 0;', 'NOP;', k=1, iters=16,
  setup='LDI P2, {:#x}\n\tR6 = [P2];\n\tM3 = R6;\n\tLDA R6, _exh_{{n}}\n\t[P2] = R6;\n\tCSYNC;'.format(EVT3),
  teardown='LDI P2, {:#x}\n\tR6 = M3;\n\t[P2] = R6;\n\tM3 = 0;\n\tCSYNC;'.format(EVT3),
  extra='_exh_{n}:\tRTX;',
  note='EXCPT 0, a handler that is only RTX: exception entry and return')

# ---- DMA against the core (MDMA1: DMA18 source, DMA19 destination, HRM ch. 19) -----------------
MDMA_SRC, MDMA_DST = 0x200A0000, 0x200A1000


def dma_start(src, dst, words, msize=4):
    """Program MDMA1 (stop mode, `msize`-byte memory accesses, `words` of 4 bytes) and start it:
    destination first, then source. msize 4: CFG 0x203/0x201; msize 16, the OS's own memory DMA
    (observed in an emulator run: CFG 0x427/0x425, MSIZE 16 bytes, PSIZE 4, SYNC): 0x427/0x425."""
    log2 = {4: 2, 16: 4}[msize]
    dst_cfg, src_cfg = (0x203, 0x201) if msize == 4 else (0x427, 0x425)
    count = words * 4 // msize
    lines = []
    for base, addr in ((MDMA_DST, dst), (MDMA_SRC, src)):
        lines += ['LDI P2, {:#x}'.format(base),
                  ('LDA R0, ' + addr) if not addr.startswith('0x') else 'LDI R0, ' + addr,
                  '[P2 + 4] = R0;', 'R0 = {} (Z);'.format(count), '[P2 + 12] = R0;',
                  'R0 = {};'.format(msize), '[P2 + 16] = R0;']
    lines += ['LDI P2, {:#x}'.format(MDMA_DST), 'R0 = {:#x} (Z);'.format(dst_cfg), '[P2 + 8] = R0;',
              'LDI P2, {:#x}'.format(MDMA_SRC), 'R0 = {:#x} (Z);'.format(src_cfg), '[P2 + 8] = R0;']
    del log2
    return '\n\t'.join(lines)


# Wait (bounded) for the destination channel to stop, then disable both and clear their status.
DMA_WAIT = '\n\t'.join([
    'LDI P2, {:#x}'.format(MDMA_DST), 'R1 = 0;', 'R3 = 0x700 (Z);', 'LDI R4, 0x40000',
    '1: R5 = [P2 + 48];', 'R5 = R5 & R3;', 'CC = R5 == 0;', 'IF CC JUMP 2f;', 'R1 += 1;',
    'CC = R1 < R4;', 'IF CC JUMP 1b;',
    '2: R5 = 0;', '[P2 + 8] = R5;', 'R5 = 7;', '[P2 + 48] = R5;',
    'LDI P2, {:#x}'.format(MDMA_SRC), 'R5 = 0;', '[P2 + 8] = R5;', 'R5 = 7;', '[P2 + 48] = R5;',
    'SSYNC;'])

B('dma_l1_same_bank', 'DMA-FAIRNESS', 'R0 = [P0];', 'R0 = [P0];', k=8, iters=64,
  kpre=dma_start('_ddr_buf2', hex(DATA_A + 0x800), 512), teardown=DMA_WAIT,
  note='MDMA1 DDR to L1 block A while the core loads from block A; the control without the DMA')
B('dma_l1_other_block', 'DMA-COLLISION', 'R0 = [I1];', 'R0 = [I1];', k=8, iters=64,
  kpre=dma_start('_ddr_buf2', hex(DATA_A + 0x800), 512), teardown=DMA_WAIT,
  note='the same DMA while the core loads from block B')
B('dma_ddr_core_ddr', 'DMA-SYSTEM', 'R0 = [P2 ++ P3];', 'R0 = [P2 ++ P3];', k=8, iters=32,
  setup='LDA P2, _ddr_buf\n\tP3 = 32;', flags=1, flush=('_ddr_buf', 256),
  kpre=dma_start('_ddr_buf2', '_ddr_buf3', 4096), teardown=DMA_WAIT,
  note='MDMA1 DDR to DDR (16 KB) while the core misses in DDR (stride 32, flushed); the control without it')

# The copy's own time (DMA-DDR-FULL): the kernel polls until the destination channel stops; the
# control polls a channel that never started. 16 KB read and 16 KB written in DDR.
DMA_POLL = '\n\t'.join([
    'LDI P2, {:#x}'.format(MDMA_DST), 'R3 = 0x700 (Z);',
    '1: R5 = [P2 + 48];', 'R5 = R5 & R3;', 'CC = R5 == 0;', 'IF !CC JUMP 1b;'])
B('dma_ddr_rate_w4', 'DMA-DDR-FULL', DMA_POLL, DMA_POLL, k=1, iters=1,
  kpre=dma_start('_ddr_buf2', '_ddr_buf3', 4096, 4), teardown=DMA_WAIT,
  note='cycles for MDMA1 to copy 16 KB DDR to DDR, 4-byte accesses')
B('dma_ddr_rate_w16', 'DMA-DDR-FULL', DMA_POLL, DMA_POLL, k=1, iters=1,
  kpre=dma_start('_ddr_buf2', '_ddr_buf3', 4096, 16), teardown=DMA_WAIT,
  note='the same with 16-byte accesses, as the OS programs its memory DMA')
B('dma_ddr_core_ddr_w16', 'DMA-SYSTEM', 'R0 = [P2 ++ P3];', 'R0 = [P2 ++ P3];', k=8, iters=32,
  setup='LDA P2, _ddr_buf\n\tP3 = 32;', flags=1, flush=('_ddr_buf', 256),
  kpre=dma_start('_ddr_buf2', '_ddr_buf3', 4096, 16), teardown=DMA_WAIT,
  note='core DDR misses during the 16-byte copy; the control without it')
