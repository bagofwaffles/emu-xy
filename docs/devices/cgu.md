# CGU0 (`devices::cgu`)

**HRM:** chapter 3, "Clock Generation Unit (CGU)", reviewed against the HRM Rev 1.0. Addresses
and reset values, Table A-3 (PDF p. 2134): `CGU0_CTL` `0x20002000` (reset `0xC00`: MSEL 12,
DF 0), `PLLCTL` `0x04`, `STAT` `0x08` (reset `0x5`), `DIV` `0x0c` (reset `0x03084844`),
`CLKOUTSEL` `0x10`, timestamp and clock-buffer registers to `REVID` `0x48`. `CTL`, Table 3-10
(p. 170–171): DF bit 0, MSEL 8–14 (0 = 128), WFI 30, LOCK 31. `DIV`, Table 3-11 (p. 172–174):
CSEL 0–4, S0SEL 5–7, SYSSEL 8–12, S1SEL 13–15, DSEL 16–20, OSEL 22–28, ALGN 29 (R0/W), UPDT 30
(R/W), LOCK 31; a zero divider means 32 (CSEL, SYSSEL, DSEL), 8 (S0SEL, S1SEL) or 128 (OSEL).
`STAT`, Table 3-16 (p. 182–184): PLLEN 0, PLLBP 1, PLOCK 2, CLKSALGN 3 read-only; ADDRERR 16,
LWERR 17, WDFMSERR 19, WDIVERR 20, PCFGERR 21 W1C. The bootloader's INIT stage decodes the same
fields, and the value it writes decodes to CSEL 2, S0SEL 2, SYSSEL 4, S1SEL 1, DSEL 4, OSEL 16.

`DIV` reads back UPDT (R/W) and reads ALGN as 0. `clocks()` treats a zero divider as the
field's maximum. `Cgu::power_on()` and `POWER_ON_CTL`/`POWER_ON_DIV` give the HRM's reset values;
the chip's default (no `cgu_reset`) still leaves `CTL`/`DIV` to the backing store.

**Modelled:** succeed-instantly. `STAT` always reads PLLEN | PLOCK (`0x5`, the HRM's reset value); writes to it are ignored. Its W1C error bits are not the model's, except ADDRERR (bit 16): on the OS board's master a refused read in the CGU's page sets it, and a write of 1 clears it (the bus keeps it, `docs/devices/measured.md`; measured on a unit: `0x00010005` after one refused read of `0x20002044`).
`CTL`, `DIV` and the rest are backing-store storage, so the post-INIT state and the OS's
reconfiguration writes are accepted as written; `DIV.ALGN` reads 0. `cgu::clocks(ctl, div, clkin)` gives the tree (CLKIN
25 MHz: VCO 800, CCLK 400, SYSCLK 200, SCLK0 100, SCLK1 200, DCLK 200, OCLK 50 MHz);
`Cgu::clocks_on(bus)` reads the registers for a board. `Cgu::post_init()` loads the INIT
stage's state at reset, built from the fields.

**Observed:** the bootloader's `init_cgu` waits on PLLEN, PLOCK, !CLKSALGN, !PLLBP; the OS waits
for PLOCK = 1 and CLKSALGN = 0 and never writes `CTL`/`DIV` directly.

**Not modelled:** relock time, the timestamp counter, clock buffers; a new frequency is not
pushed into other devices (they take their clocks from configuration).

**Tests:** `cgu::tests` (the INIT shapes and the OS clock check; the OS's and `init_cgu`'s waits end
on the first read whatever was written to `STAT`).
