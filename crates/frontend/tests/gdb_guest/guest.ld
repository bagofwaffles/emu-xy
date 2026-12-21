ENTRY(_start)
SECTIONS { .text 0x11a00000 : { *(.text.start) *(.text*) } .data 0x11800000 : { *(.data*) *(.bss*) *(COMMON) } }
