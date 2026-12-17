# emu-xy: mode 7, SYSCFG 0x00000302, BP_CFG 0x02778001, ICTL 0x00000207, DCTL 0x0000020f
# unit: mode 7, SYSCFG 0x00000306, BP_CFG 0x02778000, ICTL 0x00000207, DCTL 0x0000020f

| rule | benchmark | PRM | emu-xy | unit | emu-unit | what |
| --- | --- | --- | --- | --- | --- | --- |
| `B-ONE` | nop | 1 | 1 | 1 | 0 | one NOP |
| `B-ONE` | alu | 1 | 1 | 1 | 0 |  |
| `B-ONE` | shift | 1 | 1 | 1 | 0 |  |
| `B-ONE` | mac16 | 1 | 1 | 1 | 0 |  |
| `B-ONE` | mult16 | 1 | 1 | 1 | 0 |  |
| `B-ONE` | ldimm | 1 | 1 | 1 | 0 |  |
| `D-L1-SRAM` | load_l1 | 1 | 1 | 1 | 0 |  |
| `D-L1-SRAM` | store_l1 | 1 | 1 | 1 | 0 |  |
| `B-BUNDLE` | bundle | 1 | 1 | 1 | 0 | ALU with two loads from blocks A and B |
| `B-ONE` | pushpop1 | 2 | 4 | 4 | 0 |  |
| `B-PUSHPOP-MULTI` | pushpop4 | 8 | 10 | 10 | 0 | 4 registers each way: 4 + 4 cycles (p. 4-6) |
| `B-PUSHPOP-MULTI` | pushpop7 | 14 | 16 | 16 | 0 |  |
| `B-LINKAGE` | link | - | 8 | 7.87 | 0.13 |  |
| `B-LINKAGE` | link16 | - | 8 | 7.87 | 0.13 |  |
| `B-MAC32` | mult32 | - | 1 | 1 | 0 | 32 x 32 integer multiply |
| `B-MAC32` | mult32_chain | - | 1.88 | 1.88 | 0 |  |
| `B-TESTSET` | testset_l1 | - | 8 | 7.99 | 0.01 | TESTSET on L1 data; the word is left set after the first |
| `B-TESTSET` | testset_l2 | - | 8 | 7.87 | 0.13 |  |
| `B-TESTSET` | testset_ddr | - | 8 | 7.87 | 0.13 |  |
| `B-ONE` | divs | 1 | 1 | 1 | 0 |  |
| `H-LOAD-USE` | load_use_alu_d0 | - | 0 | 0 | 0 | load, 0 instructions, ALU use |
| `H-LOAD-USE` | load_use_alu_d1 | - | 0 | 0 | 0 | load, 1 instructions, ALU use |
| `H-LOAD-USE` | load_use_alu_d2 | - | 0 | 0 | 0 | load, 2 instructions, ALU use |
| `H-LOAD-USE` | load_use_alu_d3 | - | 0 | 0 | 0 | load, 3 instructions, ALU use |
| `H-LOAD-USE` | load_use_mac_d0 | - | 0 | 0 | 0 |  |
| `H-LOAD-USE` | load_use_mac_d1 | - | 0 | 0 | 0 |  |
| `H-LOAD-USE` | load_use_mac_d2 | - | 0 | 0 | 0 |  |
| `H-LOAD-USE` | load_use_store | - | 0 | 0 | 0 |  |
| `H-LOAD-USE` | load_use_alu_16 | - | 0 | 0 | 0 |  |
| `H-LOAD-USE` | load_use_alu_blockb | - | 0 | 0 | 0 |  |
| `H-LOAD-DAG` | load_dag_d0 | - | 3 | 3 | 0 | pointer load, 0 instructions, load through it |
| `H-LOAD-DAG` | load_dag_d1 | - | 2 | 2 | 0 | pointer load, 1 instructions, load through it |
| `H-LOAD-DAG` | load_dag_d2 | - | 1 | 1 | 0 | pointer load, 2 instructions, load through it |
| `H-LOAD-DAG` | load_dag_d3 | - | 0 | 0 | 0 | pointer load, 3 instructions, load through it |
| `H-LOAD-DAG` | load_dag_d4 | - | 0 | 0 | 0 | pointer load, 4 instructions, load through it |
| `H-DAG-RAW` | dag_raw_p_d0 | - | 4 | 4 | 0 |  |
| `H-DAG-RAW` | dag_raw_p_d1 | - | 3 | 3 | 0 |  |
| `H-DAG-RAW` | dag_raw_p_d2 | - | 2 | 2 | 0 |  |
| `H-DAG-RAW` | dag_raw_p_d3 | - | 1 | 1 | 0 |  |
| `H-DAG-RAW` | dag_raw_p_d4 | - | 0 | 0 | 0 |  |
| `H-DAG-RAW` | dag_raw_i | - | 5 | 5 | 0 |  |
| `H-DAG-RAW` | dag_raw_m | - | 1 | 1.14 | -0.14 |  |
| `H-DAG-DAG` | dag_dag | - | 0 | 0 | 0 |  |
| `H-DAG-DAG` | dag_dag_i | - | 0 | 0 | 0 |  |
| `H-DAG-DATA` | dag_data | - | 0 | 0 | 0 |  |
| `H-COMPUTE-RAW` | compute_raw_alu | - | 0 | 0 | 0 |  |
| `H-COMPUTE-RAW` | compute_raw_mac | - | 1 | 1 | 0 |  |
| `H-COMPUTE-RAW` | compute_raw_shift | - | 0 | 0 | 0 |  |
| `H-MAC-RESULT` | mac_result_alu | - | 0 | 0 | 0 |  |
| `H-MAC-RESULT` | mac_result_mac | - | 1 | 1 | 0 |  |
| `H-MAC-RESULT` | mult32_result | - | 0 | 0 | 0 |  |
| `H-ACC-RESULT` | acc_read | - | 0 | 0 | 0 |  |
| `H-ACC-RESULT` | acc_chain | - | 0 | 0 | 0 |  |
| `H-CC-BRANCH` | cc_branch | - | 0 | 0 | 0 | compare, not-taken branch, back to back |
| `H-CC-BRANCH` | cc_branch_t | - | 0 | -0.16 | 0.16 | compare, taken (bp) branch |
| `H-SYSREG` | sysreg_astat | - | 0 | 0 | 0 |  |
| `H-SYSREG` | sysreg_rets | - | 0 | 0 | 0 | RETS restored by the template before RTS |
| `H-CSYNC` | csync | - | 15 | 15 | 0 |  |
| `H-CSYNC` | csync_after_load | - | 15 | 15 | 0 |  |
| `H-CSYNC` | csync_after_store | - | 21 | 21 | 0 |  |
| `H-SSYNC` | ssync | - | 26 | 26.12 | -0.12 |  |
| `H-SSYNC` | ssync_after_store | - | 32 | 32.12 | -0.12 |  |
| `H-SSYNC` | ssync_after_mmr_write | - | 37 | 37.37 | -0.37 | PORTA_DATA_SET = 0, then SSYNC |
| `H-MMR-CORE` | mmr_core_read | 0 | 0 | 0 | 0 | L1DM_DCTL read against an L1 read |
| `H-MMR-CORE-ORDER` | mmr_core_order | - | 3 | 3 | 0 | TPERIOD written, then read |
| `H-MMR-SYS-READ` | mmr_sys_read_port | - | 47 | 46.87 | 0.13 | PORTA_DATA |
| `H-MMR-SYS-READ` | mmr_sys_read_use | - | 47 | 45.88 | 1.13 |  |
| `H-MMR-SYS-WRITE` | mmr_sys_write | - | 22 | 21.62 | 0.38 | PORTA_DATA_SET = 0 |
| `H-MMR-SYS-WRITE` | mmr_sys_write_burst | - | 22 | 21.71 | 0.29 | 32 in a row |
| `BR-COND-NT-OK` | br_nt_ok | 1 | 1 | 1 | 0 |  |
| `BR-COND-NT-MISS` | br_nt_miss | 9 | 6 | 9 | -3 |  |
| `BR-COND-T-OK` | br_t_ok | 5 | 3 | 3.58 | -0.58 |  |
| `BR-COND-T-MISS` | br_t_miss | 9 | 5 | 5.61 | -0.61 |  |
| `BR-DYNAMIC` | br_alt | - | 3 | 2.15 | 0.85 | a branch alternating taken and not taken (no bp) |
| `BR-UNCOND` | jump_s | 5 | 4 | 3.96 | 0.04 |  |
| `BR-UNCOND` | jump_l | 5 | 2 | 2.59 | -0.59 |  |
| `BR-UNCOND` | call_next | 5 | 2 | 2.6 | -0.6 | CALL to the next instruction |
| `BR-RTS` | call_rts | 10 | 4 | 4.81 | -0.81 | CALL to an RTS and back: CALL + RTS |
| `BR-INDIRECT` | call_p_rts | 10 | 7 | 7.09 | -0.09 | CALL (P2) to an RTS and back |
| `BR-INDIRECT` | jump_pc_p | 5 | 5 | 5 | 0 | JUMP (PC + P2) to the next instruction |
| `BR-INDIRECT` | call_pc_p | 5 | 5 | 5 | 0 |  |
| `LOOP-REG-LC` | lc0_write | 11 | 11 | 11.36 | -0.36 |  |
| `LOOP-REG-LTLB-IDLE` | lt0_write_idle | 1 | 11 | 11.36 | -0.36 | LC0 zero |
| `LOOP-REG-LTLB-IDLE` | lb0_write_idle | 1 | 11 | 11.36 | -0.36 |  |
| `LOOP-REG-LTLB-ACTIVE` | lt1_write_active | 11 | 11 | 11.36 | -0.36 | LT1 rewritten with its own value inside the LC1 loop |
| `LOOP-SETUP` | inner_loop1 | - | 5.01 | 4.73 | 0.28 | LSETUP, one trip of two NOPs, exit |
| `LOOP-BACK` | inner_loop8 | - | 1.02 | 1 | 0.02 | LSETUP, eight trips, seven loop-backs, exit |
| `LOOP-FIRST-SOFF` | inner_loop8_gap | - | 4.02 | 4 | 0.02 | loop top not the next instruction |
| `LOOP-BACK` | inner_loop1x4 | - | 1.02 | 1 | 0.02 |  |
| `MEM-L2-READ` | fetch_l2_nops | 1 | 1 | 1 | 0 | straight-line NOPs from L2 (64 per trip; the loop buffer cannot hold them) |
| `MEM-DDR-READ` | fetch_ddr_nops | 1 | 1.09 | 1.07 | 0.02 | straight-line NOPs from DDR, the instruction range flushed before each run |
| `F-ICACHE-HIT` | fetch_ddr_nops_warm | 1 | 1 | 1 | 0 | the same, the cache (if on) warm |
| `F-LOOP-BUFFER` | fetch_l2_loop4 | 3 | 3 | 3 | 0 | a loop of four instructions from L2 |
| `F-LOOP-BUFFER` | fetch_l2_loop5 | 1 | 1 | 1 | 0 | five against four: the instruction a 4-deep buffer cannot hold |
| `MEM-L2-READ` | load_l2 | - | 0 | 0 | 0 | the same L2 word again and again |
| `MEM-L2-READ` | load_l2_use | - | 0 | 0 | 0 |  |
| `MEM-BURST-BEAT` | load_l2_stream | - | 0 | 0 | 0 | consecutive L2 words, 2 KB |
| `D-SYS-LOAD` | load_rom | - | 0 | 0 | 0 | the boot ROM, L2 side |
| `D-WRITE-BUFFER` | store_l2 | - | 0.01 | 0 | 0.01 |  |
| `D-WRITE-BUFFER` | store_l2_burst | - | 0.25 | 0.47 | -0.21 | 32 L2 stores in a row |
| `D-DCACHE-HIT` | load_ddr_same | - | 0 | 0 | 0 | one DDR word again and again: a hit if DDR is cached, else the DDR latency |
| `MEM-DDR-READ` | load_ddr_same_use | - | 0 | 0 | 0 |  |
| `D-DCACHE-MISS` | load_ddr_line | - | 27.07 | 26.62 | 0.45 | a new 32-byte line each load, 8 KB, flushed first |
| `MEM-BURST-BEAT` | load_ddr_line_seq | - | 9.63 | 9.41 | 0.21 | consecutive DDR words, 1 KB, flushed first: one fill per eight loads |
| `MEM-DDR-PAGE` | load_ddr_page | - | 31.03 | 30.78 | 0.25 | stride 2 KB over 64 KB, flushed first |
| `MEM-DDR-PAGE` | load_ddr_page8k | - | 31.12 | 32.75 | -1.62 | stride 8 KB over 64 KB, flushed first |
| `D-WRITE-BUFFER` | store_ddr | - | 1.02 | 0.88 | 0.14 |  |
| `D-WRITE-BUFFER` | store_ddr_burst | - | 2.5 | 2.57 | -0.07 | 32 DDR stores in a row |
| `D-VICTIM` | store_ddr_line | - | 6 | 6.31 | -0.31 | a store to a new line each time, 8 KB |
| `D-SUBBANK` | subbank_same | 1 | 1 | 1 | 0 | p. 9-8: two loads of one sub-bank against blocks A and B |
| `D-L1-SRAM` | load_scratch | 0 | 0 | 0 | 0 |  |
| `MEM-L2-READ` | load_l2_cold | - | 9.01 | 9.17 | -0.16 | a new L2 line each load, 4 KB, flushed first |
| `MEM-BURST-BEAT` | load_l2_cold_seq | - | 3.25 | 3.37 | -0.12 | consecutive L2 words, 1 KB, flushed first |
| `D-WRITE-BUFFER` | store_l2_line | - | 2.01 | 1.8 | 0.2 | an L2 store to a new line each time |
| `MEM-L2-READ` | fetch_l2_cold | 1 | 1 | 1 | 0 | 64 NOPs from L2 once, the instruction range flushed first |
| `MEM-DDR-READ` | fetch_ddr_cold_long | 1 | 1.75 | 1.73 | 0.02 | 512 NOPs (1 KB) from DDR once, flushed first |
| `EVT-ENTRY` | raise14_rti | - | 20 | 20 | 0 | RAISE 14 at IVG15, a handler that is only RTI: entry, RTI, return (EVT-ENTRY + BR-RTX) |
| `EVT-ENTRY` | excpt_rtx | - | 18 | 18 | 0 | EXCPT 0, a handler that is only RTX: exception entry and return |
| `DMA-FAIRNESS` | dma_l1_same_bank | - | 0 | 0.04 | -0.04 | MDMA1 DDR to L1 block A while the core loads from block A; the control without the DMA |
| `DMA-COLLISION` | dma_l1_other_block | - | 0 | 0 | 0 | the same DMA while the core loads from block B |
| `DMA-SYSTEM` | dma_ddr_core_ddr | - | 0 | 42.54 | -42.54 | MDMA1 DDR to DDR (16 KB) while the core misses in DDR (stride 32, flushed); the control without it |
