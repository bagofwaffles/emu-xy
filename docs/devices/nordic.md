# The Nordic responder (`devices::nordic`)

A `DmaEndpoint` on UART1's TX channel (DMA12) of the master, replies into DMA13's ring.

**HRM (UART/DMA-facing part):** reviewed. DMA12 is UART1_TXDMA and DMA13 UART1_RXDMA
(Table 19-7, p. 756); the UART text puts `UART_THR`/`UART_RBR` on an 8-bit peripheral DMA bus
(§UART, p. 1038) while Table 19-3 (pp. 753–754) lists the UART channels' `PBWID` as 32-bit; the test
rings' `PSIZE` 0 (1 byte) is valid either way (`PSIZE` may not exceed the bus width). The tests'
channel words decode by Table 19-26: RX `0x1007` = EN, WNR, SYNC, `FLOW` 1 (autobuffer), `INT` 0; TX
`0x10_0005` = EN, SYNC, `INT` 1. The peer touches no UART register itself: the line rate, `UART_CLK`
and the UART's status are the `uart` and `dma` models' (outside this section), and the reply delay
(`DEFAULT_DELAY_CYCLES`, 20 000 core cycles) is the reference emulator's, not a bit-time figure. No contradiction
with the model (the two HRM bus-width statements disagree with each other, not with it).

**Greeting** (`// observed:` `ble_on_greeting` 8d5ae5c8): the Nordic sends `0x05 {flag,
revision}` on route `0x31`; the OS logs "got backplane revision" from byte 1 and stores it as
the board revision; flag `0xaa` makes it reset its BLE state and answer `0x06 {0x40}`, `0xbb`
answer `0x0d {0x18}`. The peer greets once, on the Blackfin's first frame (the OS opens the link
with `0x09`, at `0x8d5adf48`), or on a scripted `ble greet`; greeting on every `0x09` would loop
(the OS's reset path sends `0x09` again). A `0x05` from the Blackfin is answered with the
greeting. `0x09` gets `0x0a` with the configured payload (none by default: the key:value text
`ble_on_serial` parses is the board's to supply), `0x01` gets `0x02`.

**BLE-MIDI:** out, `0x22`/`0x23 {conn, ts_hi | 0x80, ts_lo | 0x80, bytes}` (`ble_send_message`
8d5af1cc) go to the `BleMidiSink` with the decoded 13-bit ms stamp; in, the script's
`ble connect` sends `0xa7 {conn, 1, address[7]}` (`ble_on_connected`; without it
`ble_midi_receive` drops data), `ble midi` sends `0x22` (`0x23` for a SysEx) stamped with the
timeline's milliseconds the way the OS encodes it, `ble disconnect` sends `0xa8`.

**Not modelled:** scanning, the antenna, DFU, the serial/MAC text, flow control.

**Tests:** `nordic::tests` (link open → greeting with the revision once; the accept recorded; a
scripted connection and note; BLE-MIDI out decoded).
