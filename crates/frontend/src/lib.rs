#![forbid(unsafe_code)]
//! `frontend`: the OP-XY emulator's window (`docs/frontend.md`).
//!
//! - [`platform`]: the [`platform::Platform`] trait the window drives, reusing the machine's
//!   own types (`devices::display::Frame`, the PSoC's LED values and battery, `devices::script::
//!   Input`); [`fake`] implements it with a test pattern, sines and an LED chase.
//! - [`os`]: [`os::OsPlatform`], the platform over the OS board (`board::os`, `board::os_io`);
//!   [`fast_start`]: its start from a snapshot of the main screen.
//! - [`runner`]: the emulation thread (slices, pacing, audio feed, published snapshot).
//! - [`remote`], [`wire`]: the window and the emulator in two processes, and the messages
//!   between them (Unix only; elsewhere the window runs the emulator in its own process).
//! - [`view`], [`leds`], [`face`], [`svg`], [`text`], [`font`], [`ui`]: GRAM to pixels, LED
//!   colours, the clickable device face (our own drawing, `assets/op-xy.svg`), the SVG-subset
//!   renderer that draws it, Inter text for the face, the 3 × 5 bitmap font (the fake's
//!   pattern), the layout and the panel's model; [`png`] writes screenshots and the goldens.
//! - [`gui`]: the window in egui: fonts and look, the face and displays as textures, the
//!   panel model drawn as egui widgets, the menus, tabs and status bar, a software painter of
//!   egui's output for PNGs without a GPU; [`hostkeys`]: winit's keys by the map's names.
//! - [`meter`]: the panel's audio meter (peak, RMS, clip, trace of what is played, with
//!   ballistics); [`spectrum`]: its spectrum analyser's bands; [`settings`]: what the window
//!   remembers (`settings.txt`: the audio view, the display's zoom).
//! - [`update`]: the check for a newer release, and its download.
//! - [`capture`]: screenshots, and videos of the display with the guest's audio.
//! - [`metrics`]: the panel's monitors (filled on the emulation thread, rates and histories on
//!   the window's); [`sampling`]: the "where" samples read from the machine.
//! - [`keymap`]: keyboard, mouse wheel and MIDI to OP-XY keys, encoders and knobs;
//!   [`keyedit`]: the window's key editor, and when the window sends its volume.
//! - [`ring`], [`resample`], [`pacing`]: the audio ring, the rate converter, real-time pacing.
//! - [`audio`], [`midi_io`]: cpal and midir, opened only at run time (never in tests).
//! - [`debug`], [`debugger`]: the debugger: its commands and machine side (breakpoints, steps,
//!   what the cores show), and its panel (registers, disassembly, memory, the command line);
//!   [`rewind`]: its ring of checkpoints, rewind and reverse-continue (`--rewind`);
//!   [`history`]: the last instructions each core executed (`--history N`).
//!
//! The binary is `emu-xy-gui` (`src/bin/emu-xy-gui.rs`).

pub mod audio;
pub mod bootsrc;
pub mod capture;
pub mod debug;
pub mod debugger;
pub mod face;
pub mod fake;
pub mod fast_start;
pub mod font;
pub mod gdb_server;
pub mod gui;
pub mod history;
pub mod hostkeys;
pub mod keyedit;
pub mod keymap;
pub mod leds;
pub mod meter;
pub mod metrics;
pub mod midi_io;
pub mod os;
pub mod pacing;
pub mod platform;
pub mod png;
pub mod reload;
/// The two-process transport is a Unix socket; elsewhere the window runs the emulator on a
/// thread of its own process (`docs/frontend.md`, "Two processes").
#[cfg(unix)]
pub mod remote;
pub mod resample;
pub mod rewind;
pub mod ring;
pub mod runner;
pub mod sampling;
pub mod saves;
pub mod settings;
pub mod setup;
pub mod spectrum;
pub mod storage;
pub mod svg;
pub mod text;
pub mod theme;
pub mod tx6;
pub mod ui;
pub mod update;
pub mod usb_midi;
pub mod view;
pub mod wire;
