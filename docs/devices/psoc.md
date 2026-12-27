# The PSoC responder (`devices::psoc`)

A `DmaEndpoint` on UART0's TX channel (DMA10) of the master; replies and unsolicited frames go
into UART0's RX ring (DMA11) through the DMA model, as the bootloader subset's `UartPeer`. Framing
by `teserial`. Script events arrive as DMA injections (route `0xff`).

**HRM (UART/DMA-facing part):** reviewed. DMA10 is UART0_TXDMA and DMA11 UART0_RXDMA
(Table 19-7, p. 756); the UART text puts `UART_THR`/`UART_RBR` on an 8-bit peripheral DMA bus
(§UART, p. 1038) while Table 19-3 (pp. 753–754) lists the UART channels' `PBWID` as 32-bit; the test
rings' `PSIZE` 0 (1 byte) is valid either way (`PSIZE` may not exceed the bus width). The tests'
channel words decode by Table 19-26: RX `0x1007` = EN, WNR, SYNC, `FLOW` 1 (autobuffer), `INT` 0; TX
`0x10_0005` = EN, SYNC, `INT` 1. The peer touches no UART register itself: the line rate, `UART_CLK`
and the UART's status are the `uart` and `dma` models' (outside this section), and the reply delay
(`DEFAULT_DELAY_CYCLES`, 20 000 core cycles) is the reference emulator's, not a bit-time figure. No contradiction
with the model (the two HRM bus-width statements disagree with each other, not with it).

**Answers** (`// observed:` sources in the module doc):

| From the Blackfin | Answer |
| --- | --- |
| `0x05 {01 04}` greeting | `0x06 {0x40}` |
| `0x01` ping | `0x02`, payload echoed |
| `0x41` key status | `0x41`, 8 configured bytes (`bootloader_keys_held`: byte 3 bit 0 or byte 1 bit 5 = held) |
| `0x43 {1, x}` | subscribe to `0x42`/`0x45`; the current bitmap if a key is held |
| `0x70 {1}` / `{0}` | open/close the PMIC pass-through |
| `0x73 {3, reg}` | `0x74 {3, reg, value}` (reply id assumed; the waiter takes it by slot, payload byte 2) |
| `0x71 {3, reg, value}` | write the PMIC register (logged `psoc pmic w rr=vv`) |
| `0x30`, `0x36` | `0x31 {mode}`, `0x37 {battery}` (pairing assumed) |
| `0x33` VBUS status (a `serial_request`, 100 ms) | `0x33 {0, 50}`: status OK, input limit 500 mA in 10 mA units (value and reply id assumed; the waiter takes it by slot). Unanswered, the OS link stays in its request and key bitmaps are lost (`power_update_vbus` 8d4d6438) |
| `0x34 {status, limit}` | logged `psoc vbus ilim`, not applied (the OS raises the limit to 1000 mA) |
| `0x40 {0, i, b2, b3}` | LED `i` = `(b2 >> 1) << 8 | b3`, bit 15 = `b2` bit 0 (72 LEDs); `{1}` all off; others recorded |
| `0x51`, `0x53 {ch, level}` | recorded |
| `0x97 {de ad be ef}` | soft reset |

**Sends** (route `0x41`): `0x42` 72-key bitmap; `0x45 {index, hi, lo}` (1–4 encoder deltas, 5,
6–7, 8–13 knobs); `0x31 {mode}`; `0x37 {state, charge, temp, current BE s16 mA, mV BE u16}`.
`0x42`/`0x45` need the subscription (configurable); a dropped event is logged.

**Observed in the OS:** key presses reach the OS as `0x42` bitmaps
(the receive hook at `0x8d5b110c` passes 'B' to the key handler at `0x8d5b0f08`, 0x48 keys), not
`0x45`; `0x45` indices 1–4 are encoder deltas (`key_event` accumulates them); power-mode requests
are id `0x31` (`psoc_poll` switches on `id − 0x31`; "type 0" is case 0); the battery is `0x37` with
the fields above (the OS's battery screen); `init_pmic`'s first call is `0x73 {3, 0x36}` (a PMIC
read of register 0x36, sent without waiting), not a message `0x36`.

**State:** the power state machine and the battery are the script's (no discharge model, no
automatic requests); the PMIC is a 256-byte register file for selector 3 (other selectors read 0,
writes ignored). Outputs (`PsocView`): LEDs, channel levels, brightness, PMIC copy, power mode,
battery, greeting/subscription. Snapshot: everything, LED outputs included.

**Tests:** `psoc::tests` — the acceptance sequence (greeting, `0x41`, `init_pmic`'s
read-modify-write of register 0x10 bits 5–6 with the pass-through and ping, LEDs, a scripted key
press before and after the subscription, an encoder turn, the release), and LEDs, power,
battery, soft reset, snapshot. The ring is read from `XCNT_CUR` as the bootloader's routine at
`0x11a009c0` does.

## The OP-1 Field

With `[board] device = "op-1-field"` the responder is that unit's backplane
(`PsocConfig::op1_field`). The link, the controls (`0x45`), the battery and the power messages are
the OP-XY's. Observed in its OS 1.7.6:

- `0x42` is an 8-byte bitmap: 58 keys, `0x00` to `0x39`.
- `0x33` is answered with id `0x35`.
- `0x4c {}` (the USB-C state) is answered `0x4d {0, 0x12, 0x21}`: attached, powered by the host.
- The keys have no LEDs. `0x40 {2, l0 … l13}` sets the 14 LEDs of the bar at the right of the
  case, which the OS fills from the first, the lowest; `0x40 {6, r, x, g, x, b, x}` sets the RGB status
  LED, on the side by the power button.

The bar is the OP-XY's: LEDs 0 to 9 white, 10 to 13, at the top, red (confirmed on the device; the
OP-XY's backplane gives those four a current setting of their own and blinks them with the status
LED's red when the battery is empty).
The OP-XY's OS sends `0x40 {2, n}`, the count lit, and `0x40 {3, r, g, b}`; the model keeps only the
last of them (`PsocOut::led_other`).

On the OP-1 Field both are kept where the OP-XY's key LEDs are (`PsocOut::leds`, the `leds.txt`
columns): the bar in 0 to 13, the status LED's red, green and blue in 14 to 16.
