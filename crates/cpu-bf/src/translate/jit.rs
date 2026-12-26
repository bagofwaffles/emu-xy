//! The Cranelift JIT module: one function per translated block (`tail` convention), a
//! trampoline the dispatcher calls to enter a block from Rust, and the helper signatures.
//!
//! A block is `fn(ctx, regs, budget, ccen, map, arena) -> i64`: the chain state a chained
//! block passes to its successor in registers (`emit.rs`). Six arguments are all the
//! AArch64 `tail` convention passes in registers (x2 to x7), so none goes on the stack.
//!
//! Code memory is owned by the `JITModule` and freed only when the whole cache is flushed
//! (`Jit::free`), never per block: an invalidated block's code stays mapped (and may still be
//! executing when its own store invalidated it) until the dispatcher flushes between runs.

use std::mem::offset_of;
use std::mem::ManuallyDrop;

use cpu_api::Regs;
use cranelift_codegen::ir::{types, AbiParam, Function, InstBuilder, Signature, UserFuncName};
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{default_libcall_names, FuncId, Module};

use super::codecache::{self, Template};
use super::ctx::Ctx;
use super::emit::{BlockInfo, Emitter, Env};
use super::helpers;
use super::irstats::IrStats;

/// A compiled block: its entry address, its code size and the template it was installed from
/// (`None` where the host has no template path or the template could not be patched).
pub struct Compiled {
    pub func: usize,
    pub size: u32,
    pub template: Option<Template>,
}

/// The run-specific values of `Env`: this run's addresses, or the placeholders a template is
/// compiled with (`codecache.rs`).
struct Holes {
    h_load: usize,
    h_store: usize,
    h_slow: usize,
    h_entry: usize,
    h_mac: usize,
    h_sys: usize,
    h_fetch: usize,
    table: usize,
    ctx: usize,
}

impl Holes {
    fn real(table: usize, ctx: usize) -> Holes {
        Holes {
            h_load: helpers::h_load as *const () as usize,
            h_store: helpers::h_store as *const () as usize,
            h_slow: helpers::h_slow as *const () as usize,
            h_entry: helpers::h_entry as *const () as usize,
            h_mac: helpers::h_mac as *const () as usize,
            h_sys: helpers::h_sys as *const () as usize,
            h_fetch: super::timed::h_fetch as *const () as usize,
            table,
            ctx,
        }
    }

    fn placeholders() -> Holes {
        use codecache::*;
        let p = |s| placeholder(s) as usize;
        Holes {
            h_load: p(SLOT_H_LOAD),
            h_store: p(SLOT_H_STORE),
            h_slow: p(SLOT_H_SLOW),
            h_entry: p(SLOT_H_ENTRY),
            h_mac: p(SLOT_H_MAC),
            h_sys: p(SLOT_H_SYS),
            h_fetch: p(SLOT_H_FETCH),
            table: p(SLOT_TABLE),
            ctx: p(SLOT_CTX),
        }
    }
}

type Trampoline = unsafe extern "C" fn(*mut Ctx, *mut Regs, usize) -> i64;

pub struct Jit {
    module: ManuallyDrop<JITModule>,
    fctx: FunctionBuilderContext,
    cctx: Context,
    sig_block: Signature,
    sig_load: Signature,
    sig_store: Signature,
    sig_slow: Signature,
    sig_entry: Signature,
    sig_mac: Signature,
    tramp: Trampoline,
    /// The code version (`Jit::version`).
    version: u128,
    /// Bytes of machine code emitted since creation.
    pub bytes: usize,
    /// Templates that could not be patched and were compiled with the real values instead
    /// (`codecache::scan`, `patch`).
    pub unpatchable: u64,
    /// `EMU_XY_EV_NEG` (negative control): translated code skips its inline pending-event
    /// test and continues after an MMR access or CLI/STI even when an event is pending.
    pub(crate) ev_neg: bool,
    /// `EMU_XY_CHAIN_NEG=spill` (negative control): translated code does not store the
    /// budget to `ctx` before a helper call, so the helper and the code after it see a stale
    /// one.
    pub(crate) spill_neg: bool,
    /// Self-nesting is modelled (`Strict::self_nest`): translated code leaves for the
    /// dispatcher after every instruction whose only effect is on the pending test's inputs.
    pub(crate) self_nest: bool,
    /// `EMU_XY_IRSTATS` (diagnostics): IR and host-code sizes by emitter phase.
    pub irstats: Option<Box<IrStats>>,
}

impl Jit {
    pub fn new() -> Jit {
        // `EMU_XY_JIT_OPT` overrides the warm tier's level (diagnostics, for A/B runs).
        let opt = std::env::var("EMU_XY_JIT_OPT").unwrap_or_else(|_| "none".into());
        Jit::with_opt(&opt)
    }

    /// A module compiling at Cranelift `opt_level` `opt` (`none`, `speed`); the translator uses
    /// `none` (`EMU_XY_JIT_OPT` overrides it, a diagnostic).
    pub fn with_opt(opt: &str) -> Jit {
        Jit::with_memory(opt, true)
    }

    /// As [`Jit::with_opt`]; without `dense`, or on a host `codemem.rs` does not serve, every
    /// block gets memory of its own from cranelift-jit's default provider (benchmarks).
    pub fn with_memory(opt: &str, dense: bool) -> Jit {
        let verifier = if cfg!(debug_assertions) {
            "true"
        } else {
            "false"
        };
        // Compile speed over code quality: blocks are short (~4 instructions) and the OS
        // compiles ~150K of them, so `speed` + `backtracking` spent ~40% of the run in Cranelift;
        // `none` + `single_pass` cut a 6 s run's wall time by a third. Since tiering (compiling
        // a block only after `TIER_AFTER` dispatches) compiles about a third as many blocks, and
        // since inline RAM access splits each load and store into blocks whose edges
        // `single_pass` spills at, `backtracking` costs ~70% more compile time and still saves
        // ~8% of the OS run.
        //
        // x86-64 Cranelift emits a `return_call` (a chained block's tail call, `emit.rs`) only
        // in functions that keep a frame pointer, and panics while emitting it otherwise; the
        // AArch64 back end has no such requirement, so its code stays as it was.
        let frame_pointers = if cfg!(target_arch = "x86_64") {
            "true"
        } else {
            "false"
        };
        #[cfg_attr(
            not(any(target_os = "macos", target_arch = "x86_64")),
            allow(unused_mut)
        )]
        let mut builder = JITBuilder::with_flags(
            &[
                ("opt_level", opt),
                ("regalloc_algorithm", "backtracking"),
                ("enable_verifier", verifier),
                ("preserve_frame_pointers", frame_pointers),
            ],
            default_libcall_names(),
        )
        .expect("cranelift JIT builder");
        // Blocks back to back instead of fresh memory for each (`codemem.rs`).
        #[cfg(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(any(unix, windows), target_arch = "x86_64")
        ))]
        if dense {
            builder.memory_provider(Box::new(super::codemem::DenseCode::new()));
        }
        let _ = dense;
        let mut module = JITModule::new(builder);
        let host = module.isa().default_call_conv();
        let i32p = AbiParam::new(types::I32);
        let i64p = AbiParam::new(types::I64);
        let mut sig_block = Signature::new(CallConv::Tail);
        // ctx, regs, budget, ccen, map, arena.
        sig_block.params = vec![i64p; 6];
        sig_block.returns = vec![i64p];
        let mut sig_load = Signature::new(host);
        sig_load.params = vec![i64p, i32p, i32p, i32p];
        sig_load.returns = vec![i64p];
        let mut sig_store = Signature::new(host);
        sig_store.params = vec![i64p, i32p, i32p, i32p, i32p];
        sig_store.returns = vec![i64p];
        // ctx, block id (a 64-bit patch slot, `codecache.rs`), instruction index.
        let mut sig_slow = Signature::new(host);
        sig_slow.params = vec![i64p, i64p, i32p];
        sig_slow.returns = vec![i64p];
        let mut sig_entry = Signature::new(host);
        sig_entry.params = vec![i64p, i32p, i32p];
        sig_entry.returns = vec![i64p];
        let mut sig_mac = Signature::new(host);
        sig_mac.params = vec![i64p, i32p, i32p];

        let mut fctx = FunctionBuilderContext::new();
        let mut cctx = module.make_context();
        // The trampoline: `fn(ctx, regs, block) -> i64 { block(ctx, regs, ctx.budget, ctx.ccen,
        // ctx.map, ctx.arena) }`: the chain state as the dispatcher set it.
        let mut sig_tramp = Signature::new(host);
        sig_tramp.params = vec![i64p, i64p, i64p];
        sig_tramp.returns = vec![i64p];
        let id = module
            .declare_anonymous_function(&sig_tramp)
            .expect("declare trampoline");
        cctx.func = Function::with_name_signature(UserFuncName::user(0, id.as_u32()), sig_tramp);
        {
            let mut b = FunctionBuilder::new(&mut cctx.func, &mut fctx);
            let sref = b.import_signature(sig_block.clone());
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            b.seal_block(entry);
            let p = b.block_params(entry).to_vec();
            let mf = cranelift_codegen::ir::MemFlagsData::trusted();
            let mut args = vec![p[0], p[1]];
            for off in [
                offset_of!(Ctx, budget),
                offset_of!(Ctx, ccen),
                offset_of!(Ctx, map),
                offset_of!(Ctx, arena),
            ] {
                args.push(b.ins().load(types::I64, mf, p[0], off as i32));
            }
            let call = b.ins().call_indirect(sref, p[2], &args);
            let r = b.inst_results(call)[0];
            b.ins().return_(&[r]);
            b.finalize(module.target_config());
        }
        module
            .define_function(id, &mut cctx)
            .expect("define trampoline");
        module.clear_context(&mut cctx);
        module.finalize_definitions().expect("finalize trampoline");
        let ptr = module.get_finalized_function(id);
        // SAFETY: `ptr` is the finalized code of a function defined above with exactly the
        // trampoline's signature; the module keeps it mapped for its lifetime.
        #[allow(unsafe_code)]
        let tramp: Trampoline = unsafe { std::mem::transmute::<*const u8, Trampoline>(ptr) };
        let isa = module.isa();
        let isa_flags: Vec<String> = isa.isa_flags().iter().map(|v| v.to_string()).collect();
        let version = codecache::hash128(&(
            env!("CPU_BF_CODE_VERSION"),
            isa.flags().to_string(),
            isa_flags,
            isa.triple().to_string(),
        ));
        Jit {
            module: ManuallyDrop::new(module),
            fctx,
            cctx,
            sig_block,
            sig_load,
            sig_store,
            sig_slow,
            sig_entry,
            sig_mac,
            tramp,
            version,
            bytes: 0,
            unpatchable: 0,
            ev_neg: std::env::var_os("EMU_XY_EV_NEG").is_some(),
            spill_neg: std::env::var("EMU_XY_CHAIN_NEG").is_ok_and(|v| v == "spill"),
            self_nest: false,
            irstats: std::env::var_os("EMU_XY_IRSTATS").map(|_| Box::default()),
        }
    }

    /// The code version of this module's output: the build's (`build.rs`) and Cranelift's
    /// settings, ISA flags and target (persistent code cache).
    pub fn version(&self) -> u128 {
        self.version
    }

    /// The persistent cache's key of block `info` compiled in this module (`codecache::key`).
    pub fn key(&self, info: &BlockInfo<'_>, flat: bool) -> u128 {
        codecache::key(
            self.version,
            info,
            [flat, self.ev_neg, self.spill_neg, self.self_nest],
        )
    }

    /// Compile a block and install it; returns its entry address, code size and, where the
    /// host has the template path (`codecache.rs`), the template it was installed from. `ctx`
    /// is the address of the run context every entry will use (the translator's, which never
    /// moves). With `dump`, the Cranelift IR and the host code go to stderr (diagnostics:
    /// `EMU_XY_DUMP`; the code shown is the template, with placeholders).
    pub fn compile(
        &mut self,
        info: &BlockInfo<'_>,
        table: usize,
        ctx: usize,
        flat: bool,
        dump: bool,
    ) -> Compiled {
        if cfg!(target_arch = "aarch64") {
            if let Some(t) = self.template(info, flat, dump) {
                if let Some(func) = self.install(&t, info, table, ctx) {
                    return Compiled {
                        func,
                        size: t.code.len() as u32,
                        template: Some(t),
                    };
                }
            }
            self.unpatchable += 1;
        }
        let vals = Holes::real(table, ctx);
        let id = self.build(info, &vals, flat, dump);
        if let Err(e) = self.module.define_function(id, &mut self.cctx) {
            panic!(
                "translator: block {:#x} failed to compile: {e}\n{}",
                info.start,
                self.cctx.func.display()
            );
        }
        let size = self.after_compile(info.start, dump);
        self.bytes += size as usize;
        self.module.finalize_definitions().expect("finalize block");
        Compiled {
            func: self.module.get_finalized_function(id) as usize,
            size,
            template: None,
        }
    }

    /// Compile `info` with placeholders for every run-specific value; `None` if the code cannot
    /// be patched (Cranelift reported a relocation or a placeholder was folded into another
    /// value; `codecache::scan`).
    pub fn template(&mut self, info: &BlockInfo<'_>, flat: bool, dump: bool) -> Option<Template> {
        use codecache::*;
        let holes = BlockInfo {
            id: placeholder(SLOT_ID),
            cell_next: hole(info.cell_next, SLOT_CELL_NEXT),
            cell_target: hole(info.cell_target, SLOT_CELL_TARGET),
            heat: hole(info.heat, SLOT_HEAT),
            fetch: hole(info.fetch, SLOT_FETCH),
            ..*info
        };
        let id = self.build(&holes, &Holes::placeholders(), flat, dump);
        // `id` stays declared and undefined: `install` defines the patched code under a new one.
        let _ = id;
        let isa = self.module.isa();
        let r = self
            .cctx
            .compile(
                isa,
                &mut cranelift_codegen::control::ControlPlane::default(),
            )
            .map(|_| ())
            .map_err(|e| format!("{e:?}"));
        if let Err(e) = r {
            panic!(
                "translator: block {:#x} failed to compile: {e}\n{}",
                info.start,
                self.cctx.func.display()
            );
        }
        let c = self.cctx.compiled_code().expect("compiled");
        let code = c.code_buffer().to_vec();
        let align = c.buffer.min_alignment;
        let relocs = !c.buffer.relocs().is_empty();
        self.after_compile(info.start, dump);
        let patches = codecache::scan(&code).filter(|_| !relocs)?;
        Some(Template {
            code,
            align,
            patches,
        })
    }

    /// The code [`Jit::install`] installs for template `t`: patched with block `info`'s values
    /// and this run's `table`, `ctx` and helpers; `None` if a patch does not apply
    /// (`codecache::patch`).
    pub fn patched(
        &self,
        t: &Template,
        info: &BlockInfo<'_>,
        table: usize,
        ctx: usize,
    ) -> Option<Vec<u8>> {
        use codecache::*;
        let mut vals = [0u64; NSLOTS];
        let h = Holes::real(table, ctx);
        vals[SLOT_CTX] = h.ctx as u64;
        vals[SLOT_TABLE] = h.table as u64;
        vals[SLOT_H_LOAD] = h.h_load as u64;
        vals[SLOT_H_STORE] = h.h_store as u64;
        vals[SLOT_H_SLOW] = h.h_slow as u64;
        vals[SLOT_H_ENTRY] = h.h_entry as u64;
        vals[SLOT_H_MAC] = h.h_mac as u64;
        vals[SLOT_H_SYS] = h.h_sys as u64;
        vals[SLOT_H_FETCH] = h.h_fetch as u64;
        vals[SLOT_FETCH] = info.fetch as u64;
        vals[SLOT_CELL_NEXT] = info.cell_next as u64;
        vals[SLOT_CELL_TARGET] = info.cell_target as u64;
        vals[SLOT_HEAT] = info.heat as u64;
        vals[SLOT_ID] = info.id;
        let mut code = t.code.clone();
        codecache::patch(&mut code, &t.patches, &vals).then_some(code)
    }

    /// Install template `t` patched for block `info` ([`Jit::patched`]); its entry address, or
    /// `None` if a patch does not apply.
    pub fn install(
        &mut self,
        t: &Template,
        info: &BlockInfo<'_>,
        table: usize,
        ctx: usize,
    ) -> Option<usize> {
        let code = self.patched(t, info, table, ctx)?;
        let id = self
            .module
            .declare_anonymous_function(&self.sig_block)
            .expect("declare block");
        self.module
            .define_function_bytes(id, u64::from(t.align), &code, &[])
            .expect("define block");
        self.bytes += code.len();
        self.module.finalize_definitions().expect("finalize block");
        Some(self.module.get_finalized_function(id) as usize)
    }

    /// Declare a block function and build its IR into `self.cctx` with the values `h`.
    fn build(&mut self, info: &BlockInfo<'_>, h: &Holes, flat: bool, dump: bool) -> FuncId {
        let id = self
            .module
            .declare_anonymous_function(&self.sig_block)
            .expect("declare block");
        self.cctx.func = Function::with_name_signature(
            UserFuncName::user(1, id.as_u32()),
            self.sig_block.clone(),
        );
        {
            let mut b = FunctionBuilder::new(&mut self.cctx.func, &mut self.fctx);
            // Every `Env` field is a patch slot (`Holes`), a signature or a flag in the cache
            // key (`Jit::key`): a new one must become one of these.
            // `tag` sets source locations only (`EMU_XY_IRSTATS`), which the code bytes do not
            // carry.
            let env = Env {
                h_load: h.h_load,
                h_store: h.h_store,
                h_slow: h.h_slow,
                h_entry: h.h_entry,
                h_mac: h.h_mac,
                h_sys: h.h_sys,
                h_fetch: h.h_fetch,
                sig_load: b.import_signature(self.sig_load.clone()),
                sig_store: b.import_signature(self.sig_store.clone()),
                sig_slow: b.import_signature(self.sig_slow.clone()),
                sig_entry: b.import_signature(self.sig_entry.clone()),
                sig_mac: b.import_signature(self.sig_mac.clone()),
                sig_block: b.import_signature(self.sig_block.clone()),
                table: h.table,
                ctx: h.ctx,
                flat,
                ev_neg: self.ev_neg,
                spill_neg: self.spill_neg,
                self_nest: self.self_nest,
                tag: self.irstats.is_some(),
            };
            Emitter::emit(&mut b, &env, info);
            b.finalize(self.module.target_config());
        }
        if self.irstats.is_some() {
            IrStats::mark_cold(&mut self.cctx.func);
        }
        if dump {
            eprintln!("jit-ir {:#x}:\n{}", info.start, self.cctx.func.display());
            self.cctx.set_disasm(true);
        }
        id
    }

    /// After `self.cctx` compiled: count the code, print the dump, clear the context. The code
    /// size.
    fn after_compile(&mut self, start: u32, dump: bool) -> u32 {
        let mut size = 0;
        if let Some(c) = self.cctx.compiled_code() {
            size = c.code_info().total_size;
            if let Some(st) = self.irstats.as_mut() {
                st.add(&self.cctx.func, c);
            }
            if dump {
                eprintln!(
                    "jit-host {start:#x} ({size} bytes):\n{}",
                    c.vcode.as_deref().unwrap_or("")
                );
            }
        }
        self.cctx.set_disasm(false);
        self.module.clear_context(&mut self.cctx);
        size
    }

    /// Enter translated code at `func`.
    ///
    /// # Safety
    /// `ctx` and `regs` must point to the live run context and register file, `func` must be an
    /// entry address this module compiled and not freed, and the caller must hold no Rust
    /// reference into the translator or the bus while the call runs (the helpers take them
    /// through `ctx`).
    #[allow(unsafe_code)]
    pub unsafe fn run(&self, ctx: *mut Ctx, regs: *mut Regs, func: usize) -> i64 {
        // SAFETY: the caller's obligations above; the trampoline was compiled from the matching
        // signature in `new`.
        unsafe { (self.tramp)(ctx, regs, func) }
    }
}

/// The module alone would leak its code memory, as it cannot know whether the code still runs.
impl Drop for Jit {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: a translator drops its `Jit` between runs, with or after every block that held
        // an entry address into the module, or goes away itself; `module` is not used again.
        unsafe { ManuallyDrop::take(&mut self.module).free_memory() }
    }
}
