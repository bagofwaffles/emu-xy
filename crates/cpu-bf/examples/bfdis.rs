//! `bfdis`: print a Blackfin+ listing of raw bytes.
//!
//! Usage: `cargo run -p cpu-bf --example bfdis -- FILE [BASE] [OFFSET] [LENGTH]`
//! BASE is the address of the first byte listed (hex with `0x`, or decimal; default 0); OFFSET
//! and LENGTH select a byte range of FILE (default: all of it).

use std::process::ExitCode;

use cpu_bf::decode::{decode, format_insn, DecodeError};

fn num(s: &str) -> Option<u64> {
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: bfdis FILE [BASE] [OFFSET] [LENGTH]");
        return ExitCode::from(2);
    }
    let data = match std::fs::read(&args[1]) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("bfdis: {}: {e}", args[1]);
            return ExitCode::FAILURE;
        }
    };
    let arg = |i: usize, d: u64| args.get(i).and_then(|s| num(s)).unwrap_or(d);
    let base = arg(2, 0) as u32;
    let off = (arg(3, 0) as usize).min(data.len());
    let len = (arg(4, (data.len() - off) as u64) as usize).min(data.len() - off);
    let bytes = &data[off..off + len];
    let mut pc = 0usize;
    while pc + 1 < bytes.len() {
        let addr = base.wrapping_add(pc as u32);
        let (n, text) = match decode(&bytes[pc..]) {
            Ok(i) => (i.len as usize, format_insn(&i, addr)),
            Err(DecodeError::Invalid { .. }) => (2, "illegal;".to_string()),
            Err(DecodeError::IllegalCombination(i)) => {
                (8, format!("illegal combination: {}", format_insn(&i, addr)))
            }
            Err(DecodeError::Truncated { .. }) => (bytes.len() - pc, "truncated;".to_string()),
        };
        let hex: Vec<String> = bytes[pc..pc + n]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        println!("{addr:08x}:  {:<24} {text}", hex.join(" "));
        pc += n;
    }
    ExitCode::SUCCESS
}
