#![deny(unsafe_code)]
// unsafe is allowed only in the translator tier's code emission and memory mapping, each site
// reviewed and documented
//! `cpu-bf` crate: the custom Blackfin+ core. It provides the instruction decoder and
//! disassembler in [`decode`] (`docs/decoder.md`), the accurate interpreter tier in [`interp`]
//! (`docs/interpreter.md`), the translator tier in [`translate`] (`docs/translator.md`) and the
//! timing model in [`timing`] (`docs/timing_model.md`).

pub mod decode;
pub mod interp;
pub mod timing;
pub mod translate;
pub mod waitloop;
