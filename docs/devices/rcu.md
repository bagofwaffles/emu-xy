# RCU0 (`devices::rcu`)

**HRM:** chapter 35, "Reset Control Unit (RCU)", reviewed against the HRM Rev 1.0. Addresses,
Table A-48 (PDF p. 2165): `RCU0_CTL` `0x20000000`, `STAT` `0x04`, `CRCTL` `0x08`, `CRSTAT`
`0x0c`, `SIDIS` `0x10`, `SISTAT` `0x14`, `SVECT_LCK` `0x18`, `BCODE` `0x1c`, `SVECT0` `0x20`,
`SVECT1` `0x24` (with the unlisted words up to `MSG` it reads `SVECT0`: a unit's read pass reads the chain's vector at each on both chips, the BF70x having one core and one vector, HRM Table 36-2; a write there is stored and not read back, what the chip does with it is not measured; with the board's `[strict] rcu_hardware`, on by default, `+0x24` reads instead the value of the RCU's previous 32-bit read: a unit's slave, read one word at a time on 2026-12-21, gave `+0x24` the value of `+0x20`, `+0x00`, `+0x04` and `+0x08` each time one was read just before it; measured on the slave only and in that one order pattern, the master's passes reading `+0x20` just before, where both readings agree; the snapshot is `RCU2` once there is such a value), `MSG` `0x60` (+set `0x64`/clr `0x68`), `REVID` `0x70`.
`CTL`, Table 35-9 (p. 1856): SYSRST 0, RSTOUTASRT 1, RSTOUTDSRT 2 (R0/W), SRSTREQEN 8,
CRSTREQEN 9, LOCK 31. `STAT`, Table 35-16 (p. 1866): HWRST 0, HBRST 1, SSRST 2, SWRST 3 (W1C),
RSTOUT 5 (RO), BMODE 8–11, error bits 16–18 (W1C); reset row HWRST | RSTOUT | BMODE. System
reset scope, Table 35-4 (p. 1848): `CRCTL.CRn`, `STAT`, `BCODE` and the RTC are kept; the
`SIDIS` and `SVECT_LCK` descriptions (p. 1864, 1870) reset them on any system reset.

**Modelled:** BMODE from configuration (1, SPI master boot, on the master); the power-on cause
bits come from the chip configuration (none by default, so `STAT` reads `0x100` as in the
reference runs; the OS board passes the HRM's HWRST, `rcu::POWER_ON_CAUSE`). RSTOUT and the error
bits 16–18 are not the model's (read 0), except that on the OS board's master the bus sets
ADDRERR (bit 16) when a read of an RCU0 hole is refused and keeps it write-one-to-clear (from the
HRM, not measured: [measured.md](measured.md), "What a refused read leaves"). `MSG` with its set/clear ports (which read 0,
Tables 35-11/35-12, as a unit does), `SVECT0`, `BCODE`, `CRCTL` and the cause bits are registers. `CTL`
reads back without its R0/W bits 0–2. `SISTAT` mirrors `SIDIS`.

**System reset.** Requests go on a `ResetSignal` (an output the OS
board polls and performs, [board.md](../board.md) "Resets"): a write of `CTL.SYSRST` (SWRST); the SEC's
system reset request for a fault (`rcu::fault_token(sid)`, from `sec`'s fault interface; the
watchdog is source 3), honoured only while `CTL.SRSTREQEN` (bit 8, Table 35-9, p. 1856: the
SYSCLK-domain sources' enable; the SEC is one, p. 1850), else logged `rcu fault <sid> (no
reset)` (SSRST); an input-script event (`rcu::script_token`: `reset system` as SYSRST, `reset
hardware` and `power cycle` with no bit). The cause bit is set when the request is made. What a
system reset keeps (`Rcu::system_reset`, also the device's `reset`): `BCODE`, `STAT` (Table 35-4,
p. 1848), `CTL.SRSTREQEN` (Table 35-9: "cleared by a hard reset"; LOCK and CRSTREQEN are
cleared by any system reset), `CRCTL` (Table 35-4; Table 35-7 says CR[n] is reset by a system
reset: contradiction left, the model keeps it), `MSG` (not in Table 35-4; the definition on
p. 1847, "all functional units except the RCU", and the boot chapter's use of it as the ROM's
message register); `CRSTAT`, `SIDIS`, `SVECT_LCK` clear (pp. 1855, 1864, 1870), `SVECT0` returns
to its power-on value (HRM p. 36-3: the `SVECTn` "are reset to default values upon a hardware or
system reset event"; the model's power-on value is 0, as the reference runs read it, where the
HRM's Table 36-2 default is `0x04000000`; the ROM model boots whatever it holds). A hardware
reset and a power cycle put the whole unit back to its power-on state (the board does it). The
unit registers itself with the SEC (`Rcu::with_sec`) as the target of its reset request.

`CTL` bits 0–2 read 0; `CRCTL` survives a system reset and `SVECT_LCK` does not. Kept as observed, against the letter of Table 35-4:
`MSG` and `SVECT0` survive a system reset (the firmware writes `SVECT0` for the boot ROM to
vector through after its reboot). Not changed: Table 35-9's reset row gives `CTL` `0x300` but its
text says a hard reset clears SRSTREQEN; the model resets `CTL` to 0.

**Observed:** `_start` writes `SVECT0 = 0x11a00000`; the routine at `0x08010270` reads `MSG` bit 16
and sets it with `MSG_SET`; the reboot path at `0x8c043304` and the bootloader's `system_reset`
11a03518 write `MSG_CLR = ~0`, `BCODE |= 0x10`, `STAT = 0xf`, `BCODE = 0` then `|= 0x10`,
`CTL |= 0x100`, `SEC0_SCTL3 = 6`, `SEC0_FCTL = 0x41`, `WDOG0_CNT = 20000000`, `WDOG0_CTL = 1` and
spin; the INIT stage tests `(STAT & 0xf00) == 0x100`.

**Tests:** `rcu::tests` (both firmware sequences, SRSTREQEN closed and open, the state through a
system reset, a software reset, the script events, the SEC registration, snapshot round trips);
`wdog::tests` (the whole reboot, every gate of the chain); `board::os_reset::tests` (a guest
program reset by the watchdog, read back after each start).
