# Debugging

emu-xy can stop and inspect any code that runs on the device, also your own firmware. It has a debugger in the window, and a server for GDB.

On a Mac, `emu-xy-gui` in these commands is `/Applications/emu-xy.app/Contents/MacOS/emu-xy-gui`.

## Open the debugger

Press Ctrl+E. The **Debugger** tab opens and its command line gets the keyboard. Escape gives the keyboard back to the device.

The tab shows the registers of both processors, the code at the current address, the call stack and the memory. The OP-XY has two processors, with the names `master` and `slave`. The OP-1 Field has only `master`.

## Commands

Enter `help` for the full list.

| Command | Action |
| --- | --- |
| `p` | Pause |
| `c` | Continue |
| `s [CORE] [N]` | Run one instruction, or N instructions |
| `b [CORE] LOC` | Set a breakpoint |
| `d [CORE] LOC` | Delete a breakpoint. `d` without an address deletes all |
| `w [CORE] LOC [LEN] [r\|w\|rw]` | Set a watchpoint. The device stops when the code writes (`w`) or reads (`r`) the memory. The default is `w` on 4 bytes |
| `dw [CORE] LOC` | Delete a watchpoint. `dw` without an address deletes all |
| `x [CORE] LOC` | Show the memory at an address or a register |
| `master`, `slave` | Select the processor. The Tab key changes between the two |
| `watch NAME LOC` | Show a value in the **Monitors** tab all the time |
| `reload` | Load the image files again and boot |

`CORE` is `master` or `slave`. `LOC` is a hexadecimal address, a function name, or a name with an offset, such as `main+0x10`.

While a watchpoint is set, the device runs much slower. Delete the watchpoints that you do not need.

### Function names

The debugger shows names when the [board file](Board-Files) gives an ELF file:

```toml
[names]
elf = "build/os.elf"
```

## Go back in time

Start the window with `--rewind`. emu-xy then keeps the last 10 seconds of the device in memory.

```sh
emu-xy-gui --rewind
```

| Command | Action |
| --- | --- |
| Ctrl+Shift+Left | Go back one second |
| `rewind SECONDS` | Go back that many seconds of device time |
| `goto TIME` | Go back to a time, in seconds |
| `rc` | Go back to the last breakpoint or watchpoint |
| `rs [CORE]` | Go back one instruction |

The device pauses at the earlier moment. When you continue, the run goes on from there.

`--rewind-every-ms`, `--rewind-keep` and `--rewind-mb` change how far back you can go and how much memory this uses.

> **Exact steps need a different tier.** The default tier, `timed`, does not repeat a run exactly. A rewind then goes near the moment, but not always to the same instruction. For exact steps, use a board file with `tier = "translator"`.

## See how the code got here

`--history N` keeps the last N instructions of each processor. The **History** section shows them, with the newest first. This option needs `--board`, and the device runs about 12 times slower.

```sh
emu-xy-gui --board my-board.toml --history 100000
```

## Use GDB

GDB must support the `bfin` architecture. The project tests with GNU GDB 18.1 from Homebrew, which does.

1. Start the window with a port number:

   ```sh
   emu-xy-gui --gdb 2331 --rewind
   ```

2. In a second terminal, start GDB with your ELF file:

   ```sh
   gdb firmware.elf
   ```

3. In GDB, connect to the device:

   ```text
   target remote :2331
   ```

If you have no ELF file, enter `set architecture bfin` before you connect.

The two processors are thread 1 and thread 2. Breakpoints, watchpoints, steps, registers and memory work as usual. With `--rewind`, `reverse-stepi` and `reverse-continue` also work.

While GDB is connected, it controls the processors. The debugger in the window shows the state, but it cannot step or continue. Enter `detach` in GDB to give the control back.

The server accepts connections only from your own computer. [The GDB design page](https://github.com/bagofwaffles/emu-xy/blob/main/docs/gdb.md) lists the limits.

## Debug a boot

A fast start begins after the boot, so it does not reach a breakpoint in the boot code. Use these options:

```sh
emu-xy-gui --boot-from-reset --break master:11a00000
```

`--break` sets a breakpoint before the first instruction runs. You can use it more than one time.

## Edit, build and run again

You do not have to close the window when you build new firmware.

- Press Ctrl+Shift+B after the build. emu-xy loads the files again and boots.
- Or start with `--watch-images`. emu-xy then does this each time that a file changes.

```sh
emu-xy-gui --board my-board.toml --watch-images
```

The breakpoints, the watchpoints and the GDB connection stay. If a new file does not load, the old firmware continues to run and the window shows the reason.
