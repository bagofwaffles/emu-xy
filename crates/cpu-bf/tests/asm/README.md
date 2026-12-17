# Hand-written assembler snippets

One file per group of PRM instruction page tables. Each non-empty line is assembled on its own
(at address 0) by `bfin-elf-as`; the bytes and the expected text are kept in `<name>.expect`
(hex bytes, a tab, the expected text). The expected text is the source line itself, or the text
after `// expect:` when the line is a `.short` directive (Blackfin+ forms the GNU assembler does
not know, encoded by hand from the PRM page given in the comment) or when the PRM spelling
differs from the one the assembler accepts.

`tests/snippets.rs` decodes every fixture and compares (after the normalisation of
`tests/common`) with the expected text; it needs no toolchain. To regenerate the fixtures after
editing a `.s` file: `WP10_REGEN=1 cargo test -p cpu-bf --test snippets` with `bfin-elf-as` and
`bfin-elf-objcopy` reachable (`BFIN_OBJDUMP` or `OPXY_IMAGES`, see `tests/common/mod.rs`).
