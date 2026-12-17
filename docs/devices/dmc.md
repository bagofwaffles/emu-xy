# DMC0 (`devices::dmc`)

**HRM:** chapter 12, "Dynamic Memory Controller (DMC)", reviewed against the HRM Rev 1.0.
Addresses Table A-30 (PDF p. 2151): only `DMC0_CTL` `0x200c0004` (reset 0) and `DMC0_STAT`
`0x200c0008` (reset `0x1`, Figure 12-19) are claimed; `CFG`, `TR0`–`TR2`, `MR`/`EMR1`/`EMR2`,
`DLLCTL` and the PHY block at `0x200c1000` stay backing-store storage. `STAT`, Table 12-27
(p. 467): IDLE 0, INITDONE 2, SRACK 3, PDACK 4, DPDACK 5, DLLCALDONE 13. `CTL`, Table 12-12
(p. 443–445): LPDDR 1, INIT 2 (R0/W), SRREQ 3, PDREQ 4, DPDREQ 5, PREC 6, ADDRMODE 8, PPREF 12,
DLLCAL 13 (R0/W).

**Modelled:** succeed-instantly. `STAT` reads IDLE | INITDONE, plus SRACK while `CTL.SRREQ`
(bit 3) is set. INITDONE is set from power-on (the HRM resets it to 0; a deliberate deviation),
so a run starting at the bootloader's `_start` with the post-INIT state (which never writes
`CTL.INIT`) also sees it. `CTL` reads back as written except INIT and DLLCAL (read 0). DDR is
the bus's RAM; self-refresh, power-down and PPREF do not stop accesses.

`CTL` bit 12 is PPREF, not the BF60x self-refresh request: SRACK follows SRREQ (bit 3), so the
OS's hand-over write of bit 12 raises no SRACK (nothing in either image waits on SRACK).

**Observed:** the bootloader's `dmc_program` writes `CTL` with INIT and polls MEMINITDONE; the
OS's hand-over polls `STAT` bit 0 then sets `CTL` bit 12, PPREF. `STAT` therefore reads `0x5`,
where the reference emulator's `read_or` gives `0x4`: a log compared against its runs shows
`r 200c0008/4=5` (the bootloader's main runs never read it).

**Tests:** `dmc::tests` (the `dmc_program` order with its MEMINITDONE poll, the OS's hand-over poll, SRACK).
