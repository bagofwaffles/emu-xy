# RTC0 (`devices::rtc`)

**HRM:** chapter 23, "Real-Time Clock (RTC)", reviewed against the HRM Rev 1.0. Addresses,
Table A-49 (PDF p. 2165): `RTC0_CLK` `0x200d1280`, `ALM` `0x04`, `IEN` `0x08`, `STAT` `0x0c`,
`STPWTCH` `0x10`, `INIT` `0x18`, `INITSTAT` `0x1c`; only these `0x20` bytes are claimed. `CLK`
fields, Table 23-8: seconds 0–5, minutes 6–11, hours 12–16, days 17–31. `IEN`, Table 23-9
(p. 998): WRDONE 0, SEC 1, MIN 2, HOUR 3, DAY 4, ALM 5, DAYALM 6, SW 7, CLKFAIL 8, EMUDIS 9.
`STAT`, Table 23-12 (p. 1002–1004): WRPEND 0, WRDONE 1, SEC 2, MIN 3, HOUR 4, DAY 5, ALM 6,
DAYALM 7, SWEXP 8, CLKFAIL 9, WRZONE 10, so `IEN` bit `n` pairs with `STAT` bit `n + 1`. Reading
`STAT` clears its event bits (not WRPEND, ALM, DAYALM); writes to it do nothing (p. 993). Writes
to the 1 Hz registers complete at the next 1 Hz tick, WRPEND set meanwhile; a second write to a
register with one pending is ignored (p. 989, 994). SEC source 61 (`0x3d`) is `RTC0_EVT`.

**Modelled:** `CLK` advancing once per timeline second from a configured start, computed on
read. Writes to `CLK`, `ALM`, `STPWTCH`, `INIT` complete at the counter's next 1 Hz tick
(`set_write_delay_ns` overrides with a fixed delay): the register takes the value, WRDONE is set
and, with `IEN` bit 0, SEC source `0x3d` is raised. Until then the old value reads back and
WRPEND reads 1.

WRDONE is cleared by a `STAT` read (writes ignored); WRPEND is produced; a second write to a
pending register is ignored. Not modelled: the HRM says a `CLK` write is incremented before it loads at the tick
(p. 989–990); the model loads the value as written. The SEC request is raised once per completion
and not withdrawn when a `STAT` read clears WRDONE (the SEC model's concern).

**Observed:** the count conversions at `0x8fed6cc0`/`0x8fed6f08` (field layout);
`rtc_write_reg` 8fed6b5a writes one register and queues a second one in software;
`rtc_irq_handler` 8fed6a18 performs the queued `INIT` write on `STAT` bit 1; `rtc_driver_open`
8fed6bac sets `IEN` bit 0, clears 1–7, installs SID `0x3d` and writes `INIT & ~0x10`; the
bootloader sets `IEN` bit 1 later. The `IEN` bit `n` ↔ `STAT` bit `n + 1`
pairing follows the ISR's callback dispatch, inferred.

**Not modelled:** alarm and stopwatch events, `INITSTAT`, other status sources. The
interrupt can be turned off (`set_irq(false)`) to reproduce the reference emulator's runs, where
the RTC never interrupts.

**Tests:** `rtc::tests` (field carry; the driver-open sequence and a queued write completing by
interrupt; no interrupt without `IEN` bit 0; snapshot with a write in flight).
