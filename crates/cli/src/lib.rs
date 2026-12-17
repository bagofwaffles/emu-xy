#![forbid(unsafe_code)]
//! `cli` crate: the headless runner's library. The `cost` subcommand ([`cost`]) is the timing
//! model's cost report over a run; `run` and `replay` ([`run`], `docs/cli.md`) run a board file;
//! [`fetch`] downloads waffle-boot.

pub mod cost;
pub mod fetch;
pub mod precompile;
pub mod run;
