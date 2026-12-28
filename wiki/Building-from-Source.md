# Building from Source

## Install the tools

1. Install [rustup](https://rustup.rs). It gets the correct Rust version for the project.
2. Install the linker for your system:
   - Mac: run `xcode-select --install`.
   - Windows: install the Microsoft C++ Build Tools with the "Desktop development with C++" workload.

Linux uses the same code, but the project does not test it.

## Build

```sh
git clone https://github.com/bagofwaffles/emu-xy.git
cd emu-xy
cargo build --release --bin emu-xy --bin emu-xy-gui
```

The programs are in `target/release/`.

Do not make a shallow clone. The build counts the commits to make the version number.

On Windows, these commands make programs without the TX-6. To include the TX-6:

1. Install a mingw-w64 GCC, for example from [MSYS2](https://www.msys2.org), and put its `bin` folder in `PATH`.
2. Run `rustup target add x86_64-pc-windows-gnu`.
3. Add `--target x86_64-pc-windows-gnu` to the `cargo build` command. The programs are then in `target/x86_64-pc-windows-gnu/release/`.

## Build and start the window

On a Mac, this script builds the programs and starts the window:

```sh
tools/run-gui.sh
```

To use a [board file](Board-Files), add its path:

```sh
tools/run-gui.sh my-board.toml
```

## Test

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Some tests need firmware files. Set `OPXY_IMAGES` to the folder with your images. Without it, these tests skip and say so. [CONTRIBUTING.md](https://github.com/bagofwaffles/emu-xy/blob/main/CONTRIBUTING.md) lists the files.

Some tests compare the results with fixtures that are not public. These tests also skip.

## Make a change

Read [CONTRIBUTING.md](https://github.com/bagofwaffles/emu-xy/blob/main/CONTRIBUTING.md) first. Do not add firmware, flash dumps or factory content to a change.

The [design pages](https://github.com/bagofwaffles/emu-xy/blob/main/docs/README.md) describe each part of the code.

## Change the wiki

The pages of this wiki are in the `wiki/` folder of the repository. Change them there, not on the website. `tools/wiki-publish.sh` copies them to the wiki.
