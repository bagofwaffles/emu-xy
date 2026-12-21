# The guest of `gdb_real.rs`

`guest.elf.hex` is `guest.c` (our own code, no library) compiled and linked with the Blackfin+
GNU toolchain, as hex, 32 bytes a line, so the tests need no Blackfin compiler:

```sh
bfin-elf-gcc -O0 -g -fno-common -nostdlib -ffreestanding -ffunction-sections \
    -fdebug-prefix-map="$PWD"=. -Wl,-T,guest.ld,-n,--build-id=none guest.c -o guest.elf
bfin-elf-objcopy -R .comment guest.elf
xxd -p -c 32 guest.elf > guest.elf.hex
```

`gdb_real.rs` names addresses in it: rebuild it only together with them.
