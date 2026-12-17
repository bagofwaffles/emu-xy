# Trace formats

The `trace` crate writes two logs, `mmr.log` and `trace.log`, in the format of the
maintainers' reference boot emulator (not public), so the two runs can be compared
line for line by a differential harness. This document is the specification; the crate's `format`
module implements it and `tests/refboot_compat.rs` checks it against a reference run.

## `mmr.log`

One line per event, in the order the events happened, each terminated by `\n`. Three kinds:

| Kind | Format | When |
| --- | --- | --- |
| MMR read | `r <addr>/<size>=<value>` | written **after** the device model has produced the value (so `value` is what the program saw) |
| MMR write | `w <addr>/<size>=<value>` | written **before** the model acts on the write (so the model's own lines follow the `w` line) |
| Model line | free text | lines from the device models and the board, such as `idle`, `raise <n>`, `rti`, `interrupt <lv> -> <evt>`, `nested <lv> at <pc>` (a same-level entry under `[strict] self_nest`, before its `interrupt` line), `sec raise <sid>[ (masked)]`, `dma<n> done`, `dma<n> autobuffer <addr>+<count>`, `timer<n> tick`, `timer<n> pulse end`, `timer<n> delay`, `delay <count>`, `time-forced`, `stub <name>`, `flash <cmd> n=<n>[ at <addr>]`, `flash erase <addr>`, `flash program <addr>+<n>`, `spi0 select`, `spi0 deselect <n>`, `bootkernel ...`, `uart<n> ...`, `bridge ...`, `emuexcpt`, `event after blocked wait` |

Field formats:

- `<addr>`: eight lowercase hexadecimal digits, zero-padded (`%08x`).
- `<size>`: the access width in bytes, decimal (`%d`); 1, 2, 4 or 8.
- `<value>`: lowercase hexadecimal with no leading zeros (`%x`), so a zero value is `0`; little-endian
  assembly of the accessed bytes, masked to the width.

Which accesses are logged: those to the system MMR space `0x20000000`–`0x2fffffff` and the core
MMR space `0x1fc00000`–`0x1fffffff`. Reads of the SPI2 memory-mapped flash window are not MMR
accesses and are not logged. Accesses a device model itself makes are not logged: a device's `ram_read`/`ram_write` and
backing-store accesses are likewise invisible.

The running line count is what `trace.log` refers to.

Model lines are emitted by the device models through `DeviceCtx::log` (devices) and
`TraceWriter::line` (the board, for `interrupt`, `rti`, `idle`, `raise`, `time-forced`). The
models own the exact wording of each; this crate only guarantees the line goes out verbatim, in
order, with a `\n`.

Newline: lines end in `\n`; the reader tolerates a trailing `\r`.

## `trace.log`

One line per function entry: `<name>\t<count>\n`, where
`count` is the number of `mmr.log` lines written before the entry executed. Only entries whose
address has a name are logged; a spliced body is logged under its original name and its trampoline
is not logged twice; that bookkeeping belongs to whoever supplies the
name table (the board), not to the writer. The writer takes a map from entry address to name and a
core's `func_entry` hook.

`rom.log` (`<op>\t<count>`, the modelled ROM calls) has the same shape; it is not written by this
crate yet.

The board writes the rest of a run directory ([board.md](board.md), "Outputs"): the capture
streams (`spi0_tx.bin`, the `dma_sink` files), `dump_<addr>.bin`, `guard.log` (`blob-write
<addr>/<size>=<value> at <where>` and `blob-pointer …` lines) and `end.json`.

## Determinism

Both logs are a function of the run. Nothing in the writers reads time or the environment; an I/O
error is held and reported at `finish`, never by changing what is written.

## Verifying

`cargo test -p trace --test refboot_compat` with `REF_RUN_DIR` pointing at a directory holding
a reference run's `mmr.log` and `trace.log`. The test parses every line, re-writes the log with this crate and requires
the bytes to be identical, and checks `trace.log`'s counts against the line count. Without the
variable it prints `skipped` and passes vacuously; it is not a pass.
