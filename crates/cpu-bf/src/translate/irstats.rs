//! `EMU_XY_IRSTATS` (diagnostics): IR instructions, IR blocks and host bytes per compile,
//! by the emitter phase that made them (`emit::tag`, carried as source locations), summed over
//! a translator's compiles and printed with its `translator:` line. Not state.

use cranelift_codegen::ir::Function;
use cranelift_codegen::CompiledCode;

use super::emit;

/// IR instructions and host bytes per compile, by the emitter phase that made them (the
/// `emit::tag` source locations), summed over compiles; printed with the `translator:` line.
#[derive(Default)]
pub struct IrStats {
    pub compiles: u64,
    pub insts: [u64; emit::tag::N],
    pub bytes: [u64; emit::tag::N],
    pub blocks: u64,
    pub cold: u64,
    pub params: u64,
    pub total_bytes: u64,
    /// Host bytes of instructions in cold blocks (laid out after the hot ones).
    pub cold_bytes: u64,
}

/// Set on the tag of an instruction in a cold block by [`IrStats::mark_cold`].
const COLD: u32 = 0x100;

impl IrStats {
    /// Before codegen: flag the tags of the instructions in cold blocks, so that the host
    /// bytes they become can be told apart (source locations do not change the code).
    pub fn mark_cold(func: &mut Function) {
        let blocks: Vec<_> = func.layout.blocks().collect();
        for blk in blocks {
            if !func.layout.is_cold(blk) {
                continue;
            }
            let insts: Vec<_> = func.layout.block_insts(blk).collect();
            for inst in insts {
                let t = func.srcloc(inst).bits();
                if (t as usize) < emit::tag::N {
                    func.set_srcloc(inst, cranelift_codegen::ir::SourceLoc::new(t | COLD));
                }
            }
        }
    }

    pub fn add(&mut self, func: &Function, code: &CompiledCode) {
        self.compiles += 1;
        for blk in func.layout.blocks() {
            self.blocks += 1;
            self.cold += u64::from(func.layout.is_cold(blk));
            self.params += func.dfg.block_params(blk).len() as u64;
            for inst in func.layout.block_insts(blk) {
                self.insts[emit::tag::index(func.srcloc(inst).bits() & !COLD)] += 1;
            }
        }
        let total = u64::from(code.code_info().total_size);
        self.total_bytes += total;
        let mut tagged = 0;
        for s in code.buffer.get_srclocs_sorted() {
            let n = u64::from(s.end - s.start);
            tagged += n;
            let t = s.loc.as_abs().bits();
            if t & COLD != 0 {
                self.cold_bytes += n;
            }
            self.bytes[emit::tag::index(t & !COLD)] += n;
        }
        self.bytes[0] += total.saturating_sub(tagged);
    }

    pub fn line(&self) -> String {
        let n = self.compiles.max(1) as f64;
        let per = |v: u64| v as f64 / n;
        let mut s = format!(
            "irstats: {} compiles, per compile: {:.1} IR insts, {:.1} IR blocks ({:.1} cold), {:.1} block params, {:.0} host bytes ({:.0} cold);",
            self.compiles,
            per(self.insts.iter().sum()),
            per(self.blocks),
            per(self.cold),
            per(self.params),
            per(self.total_bytes),
            per(self.cold_bytes)
        );
        for (i, name) in emit::tag::NAMES.iter().enumerate() {
            s += &format!(
                " {name} {:.1}/{:.0}",
                per(self.insts[i]),
                per(self.bytes[i])
            );
        }
        s
    }
}
