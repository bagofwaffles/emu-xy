# WDOG0 (`devices::wdog`)

**HRM:** chapter 22, "Watchdog Timer (WDOG)", reviewed against the HRM Rev 1.0. Addresses,
Table A-78 (PDF p. 2223): `WDOG0_CTL` `0x20046000`, `CNT` `0x04`, `STAT` `0x08`. `CTL`, Table
22-5 (p. 983): WDEN bits 4–11 (`0xAD` disables, anything else enables), WDRO bit 15 (W1C, cleared
only while disabled), power-on `0x0AD0` (Figure 22-3). `CNT` (p. 982): written only while
disabled, and that write pre-loads `STAT`. `STAT` (p. 984): decremented per SCLK0 cycle, stops
at 0; any write reloads it from `CNT`. Expiry is SEC source 3, `WDOG0_EXP` (Table 22-2, p. 981).

**Modelled:** enabling counts `STAT` down at SCLK0 (100 MHz default); `STAT` reads the count
computed from the timeline (one event, at expiry); a `STAT` write reloads from `CNT`; a `CNT`
write pre-loads `STAT` while disabled and is ignored while enabled. At zero: WDRO set, counter
stopped, line `wdog expired`, SEC source 3 raised (`sec::Request::Raise`). Whether that resets
the chip is the SEC's fault interface's and the RCU's to decide ([sec.md](sec.md),
[board.md](../board.md) "Resets"). Disabling holds the count and drops the pending expiry (generation counter). A
WDRO write of 1 clears it only when the write leaves the watchdog disabled.

Enabling resumes from `STAT` rather than reloading `CNT`. The firmware's reboot (`CNT` then
`CTL = 1`) works either way.

**Observed:** the reboot writes `CNT = 20000000`, `CTL = 1` and spins: 0.2 s at SCLK0 100 MHz;
`SEC0_SCTL3` is routed to the fault logic, which is WDOG0_EXP.

**Tests:** `wdog::tests` (the reboot sequence resets at exactly 0.2 s with SID 3 masked from the
core and the fault reaching the RCU through the SEC; every gate of the chain and the fault delays;
service, disable, snapshot).

## WDOG0 +0x800

A unit reads WDOG0's `CTL`, `CNT` and a later `STAT` again at `0x20046800` to `0x20046808`, where
the BF60x family has a second watchdog; the BF70x HRM lists none, and the words fault at +`0x400`
and +`0xC00`. The model does not serve them (they are storage); [measured.md](measured.md)
("Words a manual or a public source explains") says why it reads them as WDOG0 repeated, not a
second watchdog.
