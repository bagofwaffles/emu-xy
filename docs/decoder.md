# Blackfin+ decoder (`cpu-bf::decode`)

The decoder turns instruction bytes into a decoded form (`Insn`) that the interpreter (`docs/interpreter.md`), the translator (`docs/translator.md`) and the timing model (`docs/timing_model.md`) share. A disassembler prints that form in a syntax close to the PRM's.

**Source.** ADI, *ADSP-BF7xx Blackfin+ Processor Programming Reference*, revision 1.0, October 2016 (the PRM). Page numbers below are the PRM's own (`8-243`); the PDF page is the chapter 8 number plus 296 (8-243 is PDF page 539). Nothing was taken from the GNU simulator or binutils sources. `bfin-elf-objdump` (binutils 2.29.51 with deanm1278's Blackfin+ changes) is used only as an oracle at test time. Its output is data.

## Layout

| File | Contents |
| --- | --- |
| `crates/cpu-bf/src/decode/mod.rs` | Public types: `Insn`, `Slot`, `Operand`, `Flow`, `Target`, `MemAccess`, `Rev`, `IssueViolation`, `DecodeError`; `decode`, `parcel_len`, `table_of` |
| `regs.rs` | `Reg` (registers and the 15 ASTAT bits as separate members) and `ResSet`, a bitset over `Reg` |
| `ops.rs` | `Op`: one variant per instruction reference page, with its page, its ASTAT effects, its timing class and its Table 8-33 entry |
| `timing.rs` | `TimingClass`, the key of the timing model's base costs |
| `engine.rs` | Pattern compiler, field extraction, operand builders, read/write set rules, top-level dispatch, multi-issue assembly and issue rules |
| `tables.rs` | The encoding rows of every instruction page table except Dsp32Mac/Dsp32Mult; LoopSetup |
| `dsp.rs` | Dsp32Mac and Dsp32Mult: the TRADMAC and CMPLXMAC grammars, the 32-bit multiply rows and their mode tables |
| `disasm.rs` | `format_insn`, `format_slot` |
| `examples/bfdis.rs` | `cargo run -p cpu-bf --example bfdis -- FILE [BASE] [OFFSET] [LENGTH]`: listing of raw bytes |

## Instruction words and dispatch

Words are numbered as the PRM's figures draw them: the first 16-bit parcel in memory holds the most significant bits. A 32-bit instruction is `hw0 << 16 | hw1` and a 64-bit one `hw0 << 48 | hw1 << 32 | hw2 << 16 | hw3`, each parcel little-endian. The first parcel sets the length, from the Multi table (p. 8-326) on bits 15:11:

| bits 15:11 | Class | Length |
| --- | --- | --- |
| `0----`, `10---` | MAIN16A, MAIN16B | 2 |
| `110-0`, `111--` | MAIN32A, MAIN32B | 4 |
| `11011` | MAIN64 (Rev 2.0) | 8 |
| `11001` | SLOTM ∥ SLOT0 ∥ SLOT1: a Dsp32 word with its M bit set, then two 16-bit instructions | 8 |

`decode` reads a 16-bit parcel and matches it against the 16-bit table. A 32-bit word goes by bits 31:28 and 26:25 to Dsp32Mac/Dsp32Mult (`dsp.rs`), Dsp32Alu, Dsp32Shf/ShfImm, LoopSetup or the other 32-bit rows. A 64-bit word goes to the MAIN64 rows or is assembled as a bundle.

## Tables and the PRM pages they come from

A row is a bit pattern written as the PRM's figure draws the instruction. `0`/`1` are the figure's fixed bits and the table's selector values. Letters are fields, and every bit carrying a letter belongs to that letter's field. `-` marks a bit the row leaves free. A row also carries the operation (`Op`), a syntax template, the operand builders, and which operands are written, read and written, or only read. On top of that come implicit reads and writes, the memory access, the control-flow class and the revision marker. Rows are tried in order; the first whose fields are all valid wins. A unit test checks that every field of every row is contiguous, which catches a letter used twice by mistake.

| PRM table | Page | Figure | Rows in |
| --- | --- | --- | --- |
| ALU2op | 8-243 | 8-76 | `t16_rows` |
| BrCC | 8-244 | 8-77 | `t16_rows` |
| CC2Dreg | 8-245 | 8-78 | `t16_rows` |
| CC2Stat, CBIT | 8-246 | 8-79 | `t16_rows` |
| CCFlag | 8-247 | 8-80 | `ccflag` |
| CCMV, GDST, GSRC | 8-249 | 8-81 | `t16_rows` |
| CacheCtrl, PREGA | 8-250 | 8-82 | `t16_rows`, `CACHE` |
| CallA | 8-251 | 8-83 | `t32_rows` |
| Comp3op | 8-251 | 8-84 | `t16_rows` |
| CompI2opD, CompI2opP | 8-252, 8-253 | 8-85, 8-86 | `t16_rows` |
| DAGModIk, DAGModIm | 8-253, 8-254 | 8-87, 8-88 | `t16_rows` |
| Dsp32Alu and its option tables (A0_HL to XMODE) | 8-255 to 8-264 | 8-89 | `alu_rows` |
| Dsp32Mac, CMODE, CMPLXMAC, CMPLXOP, MAC0/1, MML, MMOD tables, NARROWING_CMODE, TRADMAC | 8-264 to 8-285 | 8-90 | `dsp.rs` |
| Dsp32Mult, M32MMOD, M32MMOD1, M32MMOD2, MUL0/1 | 8-285 to 8-301 | 8-91 | `dsp.rs` |
| Dsp32Shf | 8-301 | 8-92 | `shf_rows` |
| Dsp32ShfImm, AHSH4, AHSH4S, AHSH4VS, ASH5, ASH5S, LHSH4, LSH5 | 8-305 to 8-308 | 8-93 | `shf_rows` |
| DspLdSt | 8-308 | 8-94 | `dspldst` |
| Jump32 | 8-310 | 8-95 | `t64_rows` |
| LdImm | 8-311 | 8-96 | `t64_rows` |
| LdImmHalf, DST, DST_H, DST_L | 8-312, 8-313 | 8-97 | `t32_rows` |
| LdSt, Ldp | 8-314, 8-322 | 8-98, 8-105 | `ldst` |
| LdStAbs | 8-316 | 8-99 | `t64_rows` |
| LdStExcl | 8-317 | 8-100 | `t32_rows` |
| LdStII, LdpII | 8-318, 8-322 | 8-101, 8-106 | `t16_rows` |
| LdStIIFP, LdpIIFP | 8-319, 8-323 | 8-102, 8-107 | `t16_rows` |
| LdStIdxI | 8-320 | 8-103 | `t32_rows` |
| LdStPmod | 8-321 | 8-104 | `t16_rows` |
| Linkage | 8-323 | 8-108 | `t32_rows` |
| Logi2Op | 8-324 | 8-109 | `t16_rows` |
| LoopSetup, LC | 8-325, 8-326 | 8-110 | `loop_setup` |
| Multi | 8-326 | 8-111 | `engine::decode`, `parcel_len` |
| NOP16, NOP32 | 8-327 | 8-112, 8-113 | `t16_rows`, `dsp.rs` |
| ProgCtrl | 8-328 | 8-114 | `t16_rows` |
| Ptr2op | 8-329 | 8-115 | `t16_rows` |
| PushPopMult | 8-330 | 8-116 | `t16_rows` |
| PushPopReg, POPREG, PUSHREG | 8-331, 8-332 | 8-117 | `t16_rows` |
| RegMv, GDST, GSRC | 8-332, 8-333 | 8-118 | `t16_rows` |
| UJump | 8-334 | 8-119 | `t16_rows` |
| Constant types (bimm32 to uimm5nznegpos) | 8-334 to 8-342 | | operand builders `S`, `U`, `NegNz`, `Pc`, `Abs`, `ShOp`/`ShAmt` |
| Register types (BREG to SYSREG3) | 8-342 to 8-350 | | `Reg`, `engine::greg` |
| Issuing Parallel Instructions, Tables 8-33, 8-34 | 8-351 to 8-357 | | `Op::parallel32`, `Row::s16`, `engine::bundle` |

Instruction reference pages (pp. 8-2 to 8-242) give each `Op` its name, page and ASTAT table, and supply the semantics behind the implicit operands: Search uses P0 and A0/A1 (p. 8-34), and the byte operations take their alignment from I0/I1 (pp. 8-221 to 8-235).

## The decoded form

`Insn` holds the length (2, 4 or 8), a bundle flag, and the slots (one for a plain instruction; three for a bundle, in issue order: the 32-bit slot, then 16-bit slots 0 and 1). It also holds the union of the slots' read and write sets, and, on an error, the issue rules broken. Each `Slot` carries:

- `op`, the PRM operation, and `group`, the page table it came from;
- `operands`: registers identified (`Reg`, `Lo`/`Hi`/`Byte` halves, `Pair`, `Acc`, `AccPair`, `Astat`); immediates sign- or zero-extended and scaled as the PRM's constant types specify (`Imm`); PC-relative targets as byte offsets (`PcRel`); absolute addresses (`Abs`); register ranges; and the option text a field selects;
- `reads` and `writes`: `ResSet`s over registers and the 15 ASTAT bits individually;
- `mem`: kind (load, store, exclusive load or store, read-modify-write, cache line), width, count;
- `flow`: `Seq`, `Jump`, `CondJump { when_cc, bp }` (`bp` is BrCC's static prediction bit), `Call`, `Return(RETx)`, `LoopSetup { lc, top, bottom }`, `Event`;
- `timing`: a `TimingClass`;
- `rev`: `Base`, or the PRM's revision for Blackfin+ forms;
- `slot16_ok`: allowed in a 16-bit slot.

Rules applied to every read and write set:
- A write to a register half or byte (`r0.l`, `a0.x`) also reads the register.
- A written AC0 or V also writes AC0_COPY or V_COPY (p. 1-8).
- Writing an I register (post-modify, `I += M`, `I += 2`) reads its L and B registers (circular addressing, p. 6-8).
- A call writes RETS.
- A whole-ASTAT operand (`astat = r0`, `[--sp] = astat`) reads or writes all 15 bits.
- ASTAT writes come from the operation's ASTAT table (the bold italic entries of the 89 tables in chapter 8), with three refinements:
  - TRADMAC operations write the AV bits of the units that actually accumulate.
  - AShiftAcc and LShiftA write AV1 rather than AV0 for A1.
  - CC2Stat writes the named bit.

**Timing classes.** The PRM has no per-instruction cycle table. A search of chapter 8 finds none. The classes are therefore derived from the pipeline description:
- chapter 4, pp. 4-4 to 4-6: MAC and video units in EX1; ALU and shifter in EX2; accumulators written at the end of EX2; multi-cycle instructions, with push and pop multiple taking one decode cycle per register;
- branches and prediction, pp. 4-6 to 4-26;
- hardware loops, p. 4-27;
- the synchronising, exclusive and TESTSET instructions of chapter 7.

There is one variant per behaviour: `Nop`, `Alu`, `AluAcc`, `Shift`, `Video`, `Mac16`, `Mac32`, `MacCmplx`, `Divide`, `Move`, `SysRegMove`, `LoadImm`, `Dag`, `Load`, `Store`, `Exclusive`, `PushPop`, `PushPopMulti`, `Linkage`, `BranchCond`, `Jump`, `Call`, `BranchIndirect`, `Return`, `LoopSetup`, `CcOp`, `Sync`, `Idle`, `Event`, `InterruptMask`, `Cache`, `TestSet`. Cycle values belong to the timing model (`docs/timing_model.md`).

## Blackfin+ additions

The PRM marks Blackfin+ encodings in a "Rev" column. It does not define the column; the decoder reads it as the instruction-set revision, and the values are 2.0, 2.1, 2.1.1 and 2.2. The MAIN64 class carries 2.0 in the Multi table. Decoded slots report the revision in `Slot::rev`.

| Rev | Addition | Page |
| --- | --- | --- |
| 2.0 | 64-bit instructions (Multi MAIN64): LdStAbs (`r0 = [uimm32]` and the other sizes and stores), LdImm (`reg = imm32`, any register group), Jump32 (`jump.a`/`call.a` absolute, `jump`/`call` with a 32-bit PC-relative offset) | 8-310, 8-311, 8-316, 8-326 |
| 2.0 | `Dreg = !cc` (CC2Dreg OPC 10) | 8-245 |
| 2.0 | AddSubAC0: `Dreg = Dreg + Dreg + ac0`, `Dreg = Dreg - Dreg + ac0 - 1` | 8-255 |
| 2.0 | Complex MAC (CMPLXMAC: `a1:0 (+/-)= cmul (...)`, with move to a register or narrowing to a pair; CMODE and NARROWING_CMODE) | 8-266 |
| 2.0 | LoopSetup with an immediate count (ROP 10, `lsetup (end) lc = uimm10`), `lsetupz`, `lsetuplez` | 8-325 |
| 2.1 | 32 x 32 multiply and MAC through `a1:0` (Mac32, Mac32WithMv, `Dreg = a1:0`, Mult32 to a register or a register pair; M32MMOD tables) | 8-285 to 8-289 |
| 2.1 | MvDregToAx with (x)/(z) (XMODE) and MvDregToAxDual `a1 = Dreg (x/z), a0 = Dreg (x/z)` | 8-255, 8-262, 8-264 |
| 2.1.1 | `<<<` spelling of the non-saturating arithmetic left shift and the `>>> uimm` negated-immediate tables (AHSH4, AHSH4S, AHSH4VS, ASH5, ASH5S) | 8-306, 8-307 |
| 2.1.1 | `sti idle Dreg` | 8-328 |
| 2.2 | Exclusive loads and stores (`(excl)`, result in CC), `syncexcl` | 8-317 |

The Blackfin+ core also adds the dynamic branch predictor and the 32-bit MAC hardware (pp. 1-1, 4-15). Neither changes any encoding.

## PRM ambiguities and the decisions taken

1. **Yellow cells in the figures.** These are bit 27 (M) of the Dsp32 figures, all of NOP16, LdStExcl's low parcel and Jump32's last parcel. The PRM's legend (p. xxxii, "Shaded bits are reserved") covers only the grey cells. The decoder treats a yellow cell as fixed to the value shown. The one exception is M, whose value 1 makes a bundle (Multi table). LdStExcl and Jump32 therefore require a zero last parcel.
2. **DEAD bits** of Dsp32Alu (23:22, 24) and Dsp32Shf/ShfImm (22:21) are white but named DEAD. The decoder requires them to be zero. objdump rejects them in Dsp32Alu and ignores them in Dsp32Shf (class OD-ALU-LAX).
3. **Fields a row does not use are free.** The PRM's rows give no value for some fields, and the decoder accepts any value in them. The cases are:
   - LoopSetup's IMM, and REG in `lsetup (s, e) lc`;
   - PushPopMult's unused range;
   - CCFlag's X/Y in the accumulator compares;
   - CC2Dreg's REG in `cc = !cc`;
   - the destination and source fields of Dsp32 rows that use none;
   - the H bits of an inactive MAC unit;
   - W1, MM and the H bits of CMPLXMAC rows;
   - the DUMMY parcel of LdImm;
   - the register fields of `syncexcl`.
   objdump requires zero in several of these (class OD-UNUSED-FIELD).
4. **Field-to-operand order** in the Dsp32 rows: the tables spell `DREG = DREG + DREG` without naming fields. The decoder uses DST0 for a single destination, (DST1, DST0) in that order for dual ones, and (SRC0, SRC1) for sources. In Dsp32Shf the shifted value is SRC1 and the magnitude SRC0.L. In Pack the first operand is SRC1. Every such row that objdump knows compares equal, and the assembler snippets agree. **MvDregToAxDual** (Rev 2.1) is unverified by either tool. The decoder takes `a1` from SRC1 (option S) and `a0` from SRC0 (option X).
5. **LoopSetup ROP 10** (`lsetup (end) lc = uimm10`): the figure does not draw this form. The decoder takes the count from bits 19:10, which are SOFF, IMM, REG and LOP of the other forms and the only contiguous 10-bit reading. A count field of 0 means 0xFFFFFFFF: the `uimm10` iencode attribute (p. 8-339) and "a constant loop count of -1 ... loads 0xffffffff" (p. 8-133). The start is the next instruction. This is unverified by any tool, since neither objdump nor gas knows the form.
6. **`lsetupz` / `lsetuplez` start.** The PRM syntax shows only the end offset, but the encoding keeps SOFF. The decoder keeps the start in the flow, and in the text as `lsetupz (start, end)`.
7. **LoopSetup offsets are unsigned**: SOFF 4 to 30 and EOFF 4 to 2046 bytes (pp. 8-132, 8-339). objdump sign-extends both (class OD-LSETUP-SIGN).
8. **Shift immediates.** A 6-bit field outside the AHSH4/ASH5/LHSH4/LSH5 tables is invalid: `01----`/`10----` in the 16-bit forms, and `110000` or `100000` (the negated magnitude 16 or 32). The rotate immediate is a signed imm6.
9. **M32MMOD1** (p. 8-288) lists no default, `fu` or `m` mode for `Dreg = (a1:0 op Dreg * Dreg)`. The decoder follows the table and rejects those modes.
10. **Rows that name the D-register page for a P-register form.** These are LdpIIFP (`PREG = [fp - x]`, page column "LdM32bitToDreg"), the LdStIIFP P store, and the LdStAbs P load and store. They are decoded as LdM32bitToPreg and StPregToM32bit, the operations they perform.
11. **LdStPmod with PTR = IDX** "functions as a simple, non-incrementing" access (p. 8-174 and the same paragraph on the other load and store pages). It is printed `[p0]` and does not write the pointer.
12. **CBIT** (p. 8-246) lists az, an, aq, rnd_mod, ac0, ac1, av0, av0s, av1, av1s, v and vs. Other codes, including ac0_copy, v_copy and cc, are invalid. `CC = CC` is illegal (p. 8-136).
13. **POPREG** lists no D or P groups. The decoder rejects `Dreg = [sp++]` in the PushPopReg encoding; those pops use LdSt, as the firmware does. `sp = [sp++]` through LdSt is rejected: "causes an undefined instruction exception" (p. 8-150).
14. **MvRegToReg** "supports all processor core registers" (p. 8-64), and GDST/GSRC list every group except 101 and the unlisted group-100 codes. The decoder accepts every listed pair. objdump enforces a restriction matrix the BF70x PRM does not state (class OD-REGMV). Whether hardware raises an illegal-use exception for some of these pairs is an open question.
15. **Multi-issue rules** (pp. 8-35, 8-351 to 8-357). The decoder enforces these:
    - the 32-bit slot is a Dsp32 word with M = 1, or MNOP (Multi table);
    - each 16-bit slot is a 16-bit encoding of an operation in Table 8-34, read as its 16-bit encodings; Table 8-34 also names LdStIdxI and LdStAbs, which cannot occupy a 16-bit slot;
    - at most one store;
    - a P-register load only in 16-bit slot 0;
    - Search only with one P0 load and one NOP (p. 8-35).

    Two rules are advisory (`Insn::advisories`), because the shipped firmware breaks them:
    - Table 8-33's list of 32-bit operations: it omits operations objdump decodes in bundles and the PRM itself shows in examples;
    - Table 8-33's footnote "may not combine SHIFT/ROTATE with STORE using Preg + Offset". *Observed:* the OS and bootloader L1 code issue `Rx = ROT Ry BY 0 || [FP + off] = Rz || ...`, for example at OS 0x11A003BA and bootloader 0x11A0035E.

    *Observed:* the firmware also stores P registers through LdStII (`[sp + 0xc] = p3`) in a 16-bit slot. Table 8-34 lists only LdSt for StPregToM32bit; the decoder accepts the LdStII and LdStIIFP forms.

    A bundle that breaks an enforced rule returns `DecodeError::IllegalCombination` with the decoded slots and the rules. This keeps it distinct from an unknown opcode (EXCAUSE 0x22 versus 0x21 in the interpreter).
16. **ASTAT tables that disagree with their pages.** These are recorded as they were resolved:
    - Raise (p. 8-144) and Sync (p. 8-157) mark CC. Nothing in either description writes CC, so the decoder records no CC write. This is an open question.
    - AddSubAC0 (p. 8-10) does not mark AC0 among the bits it writes; the decoder follows the table. Also an open question; the interpreter writes AC0 (`docs/interpreter.md`, decision 6).
    - TestSet has no ASTAT table, but its description sets CC; the decoder records the CC write.
17. **The Rev column** is undefined in the PRM. See "Blackfin+ additions".

## Comparing with objdump

`tests/common/mod.rs` normalises both texts before comparison:
- lower case;
- `/* ... */` comments dropped;
- objdump's `0x0x` corrected;
- whitespace removed, except one space between two word characters;
- the final `;` dropped;
- every numeric literal (decimal or hex, with its sign where it is a sign) replaced by its value modulo 2^32.

Then six rewrites apply. Each has a negative control in `tests/normalise.rs`.

| Rule | objdump | PRM / decoder | Reason |
| --- | --- | --- | --- |
| R1 | `R0 = R1 + R2` | `r0 = r1 + r2 (ns)` | the NSAT/SAT/SAT2 tables spell the default `(ns)` (pp. 8-261, 8-262) |
| R2 | `(A1:0) += R6 * R1` | `a1:0 += r6 * r1` | PRM spelling of the accumulator pair (p. 8-285) |
| R3 | `A1 = R0` | `a1 = r0 (x)` | XMODE spells the default sign extension (p. 8-264) |
| R4 | `P0 = P1 << 0x1` | `p0 = p1 + p1` | Comp3op `PREG = PREG + PREG` with one source (p. 8-251) |
| R5 | `R0 = [P0 ++ P0]` | `r0 = [p0]` | "functions as" the non-incrementing access (p. 8-174) |
| R6 | `(R5:4) = ...` | `r5:4 = ...` | DREG_PAIR spelling (p. 8-345) |

PC-relative targets print as absolute addresses on both sides. objdump's syntax otherwise already matches the PRM's (including `<<<`), so no other rewrite is needed.

**Harness.** The tests find objdump through `$BFIN_OBJDUMP`, then `$OPXY_IMAGES/../tools/blackfin-plus-gnu/install/bin`, then `PATH`. It runs as `-b binary -m bfin -D -z`.
- *Linear mode (images).* objdump runs in pieces of about 256 KB, split at the decoder's instruction starts. Instructions are compared only at addresses where both sides start one, and the counts of starts only one side has are reported.
- *Fuzz mode.* Every candidate sits at the start of a 16-byte slot padded with zero bytes, so objdump is back in step at each slot.
- *Aborts.* objdump aborts (SIGABRT) on some encodings. A piece that aborts is bisected down to the instruction, which is recorded as an abort (class OD-ABORT).
- *Dispositions.* Every difference must fall into a class of `tests/common/disposition.rs`, or the test fails. A class does not accept a difference by its table alone. It checks the fields that put the encoding outside the PRM's table, using the PRM's mode lists re-transcribed in the test and the fixed bits of each row, without asking the decoder. The negative control `tests/normalise.rs::dispositions_do_not_swallow_valid_encodings` presents valid encodings as differences and requires every class to refuse them.
- *Target check.* The image test also counts the in-block branch and loop targets of the decoder's own decoding (Jump32, CallA, UJump, BrCC, LoopSetup) and how many land on one of its instruction starts. This is independent evidence for the operand decoding of the forms objdump does not know.
