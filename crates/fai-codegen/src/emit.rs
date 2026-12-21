//! Translating Core IR to Cranelift IR.
//!
//! [`compile_def`] declares and defines, for one lowered definition, the code of
//! its entry and lifted functions, the static (immortal) closure that represents
//! it as a value, and the static string literals it uses. The same path drives
//! both back ends (AOT object emission and the in-process JIT) through the
//! [`Module`] trait.
//!
//! A **direct-callable** definition — non-row-polymorphic with at least one
//! parameter — uses a register-passing entry `fn(env, a0, …, aN) -> ret`: a
//! saturated direct call passes its value arguments in registers (a scalar
//! `Float` as an `f64` register), skipping the spilled argument array. Every other
//! function — lifted lambdas, row-polymorphic and nullary entries — keeps the
//! uniform `fn(env: *const i64, args: *const i64) -> i64` convention: parameters
//! are read from `args`, captures from `env`. Known nullary initializers are
//! called directly with both pointers null. The
//! first-class value form always uses the uniform convention, so a register entry
//! is reached for that form through a bridging wrapper (the static closure's code).
//! Values are uniform tagged 64-bit words (except an unboxed scalar `Float`).
//! `Dup` and `Drop` lower to inline reference-count code — a tag-check (elided for
//! a statically always-boxed type), then an in-place increment or a
//! decrement-and-conditional-free — calling the runtime only to reclaim memory
//! (`fai_free` for a boxed leaf, `fai_drop_dead` for a variable-shape cell) or,
//! for a boxed value of unknown (polymorphic) type, falling back to `fai_drop`.
//! An unknown immediate value skips that call after its tag check.

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::immediates::Ieee64;
use cranelift_codegen::ir::{AbiParam, Block, FuncRef, InstBuilder, MemFlags, Value, types};
use cranelift_codegen::ir::{StackSlot, StackSlotData, StackSlotKind, TrapCode};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module};
use fai_core::NicheKind;
use fai_core::bounds::{BoundSig, Bounds, ResultSig};
use fai_core::ir::{
    CExpr, ClosureAlloc, CoreFn, DataShape, ExprKind, FieldIndex, FnAbi, FnId, Lit, LoweredDef,
    Prim, Repr,
};
use fai_resolve::{DefId, LocalId};
use fai_runtime as rt;
use fai_types::{Con, RowEnd, Ty};
use rustc_hash::{FxHashMap, FxHashSet};

mod decimal;
mod literals;

/// Reserved callback evidence; a real native code address cannot be this value.
const CALLBACK_INT_SUB: i64 = 1;

/// Builds the exported code symbol for a definition.
#[must_use]
pub fn code_symbol(namer: &dyn Fn(DefId) -> String, def: DefId) -> String {
    namer(def)
}

/// Builds the exported static-closure symbol for a definition.
#[must_use]
pub fn closure_symbol(namer: &dyn Fn(DefId) -> String, def: DefId) -> String {
    format!("{}__closure", namer(def))
}

/// Builds the symbol of a definition's token-taking specialized entry (the target
/// of a forwarded saturated direct call).
#[must_use]
pub fn reuse_symbol(namer: &dyn Fn(DefId) -> String, def: DefId) -> String {
    format!("{}__reuse", namer(def))
}

/// Bounds-check-elimination inputs for code generation: a definition's inferred
/// entry facts (difference constraints over its parameters, used to seed the fact
/// graph at the function entry) and each callee's result facts (consulted when a
/// `let` binds a saturated call). `shadow` retains an "elided" check but routes
/// its failure to a distinct abort, so generative testing turns any unsound
/// elision into a loud failure rather than a silent out-of-bounds access.
pub struct Bce<'a> {
    /// A definition's entry-fact signature (facts assumable about its parameters).
    pub entry_of: &'a dyn Fn(DefId) -> BoundSig,
    /// A definition's result-fact signature (its result's length/bounds relative
    /// to its parameters).
    pub result_of: &'a dyn Fn(DefId) -> ResultSig,
    /// Whether to emit the bounds-check-elimination shadow check (testing only).
    pub shadow: bool,
    /// Whether the whole program uses concurrency (its reachable effects include
    /// `Concurrency`). When set, a value may be shared across tasks, so the inlined
    /// reference counting (non-atomic) and the inlined thread-local allocator
    /// fast-path (which caches the pool base across a task's potential migration)
    /// are unsound: code generation routes reference-count operations to the
    /// branchful runtime `fai_dup`/`fai_drop` and array allocation to the runtime
    /// allocator instead. A single-threaded program (the common case) leaves this
    /// `false` and keeps the fully inlined fast paths — zero cost when unused.
    pub concurrent: bool,
}

fn empty_entry(_: DefId) -> BoundSig {
    BoundSig::default()
}

fn empty_result(_: DefId) -> ResultSig {
    ResultSig::default()
}

impl Bce<'static> {
    /// The no-facts configuration: no entry/result facts and no shadow check, so
    /// every inline `Array` access keeps its bounds check. Used by IR-shape tests
    /// and any caller without the interprocedural fact queries.
    #[must_use]
    pub fn none() -> Self {
        Bce { entry_of: &empty_entry, result_of: &empty_result, shadow: false, concurrent: false }
    }

    /// Like [`none`](Self::none) (no interprocedural facts — for a synthetic
    /// definition with no source binding, e.g. a combined or fused loop) but
    /// carrying the program's `concurrent` mode, so a synthetic loop reference-counts
    /// and allocates with the same thread-safety as the rest of the program.
    #[must_use]
    pub fn synthetic(concurrent: bool) -> Self {
        Bce { entry_of: &empty_entry, result_of: &empty_result, shadow: false, concurrent }
    }
}

/// Declares one lowered definition's functions and static closure, defines the
/// closure data, and **builds** (but does not compile or define) each function
/// body, pushing a `(FuncId, Context)` job per body onto `jobs`. The IR building
/// mutates `module` (declaring callees, runtime imports, and string data), so it
/// is serial; the caller compiles the collected jobs — the expensive step —
/// however it likes (the JIT does so in parallel, the AOT path serially).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_def<M: Module>(
    module: &mut M,
    lowered: &LoweredDef,
    namer: &dyn Fn(DefId) -> String,
    arity_of: &dyn Fn(DefId) -> usize,
    signature_of: &dyn Fn(DefId) -> FnAbi,
    borrows_of: &dyn Fn(DefId) -> Vec<bool>,
    bce: &Bce,
    jobs: &mut Vec<(FuncId, Context)>,
) {
    let base = namer(lowered.def);
    let abi = signature_of(lowered.def);
    // The entry's inferred bounds facts (over its source parameters), seeded into
    // the fact graph for `fn0` only; lifted lambdas get no seed.
    let entry_facts = (bce.entry_of)(lowered.def);
    let uniform_sig = code_signature(module);
    let arity = lowered.entry().params.len();
    // The entry (`fn0`) of a direct-callable definition uses the register ABI;
    // every lifted lambda keeps the uniform array ABI (reached through `apply_n`).
    let entry_sig = entry_signature(module, arity, &abi);

    // Declare every function (entry exported, lifted lambdas local). When this
    // definition also emits a separate reuse-entry object (a forward target), that
    // object reconstructs the same body and may reference a capturing lambda's
    // function pointer (`{base}__fn{i}`, which it imports), so the lambdas must be
    // exported here for the cross-object reference to link.
    let lambdas_exported = lowered.reuse_entry.is_some();
    let mut fn_ids = Vec::with_capacity(lowered.fns.len());
    for i in 0..lowered.fns.len() {
        let name = if i == 0 { base.clone() } else { format!("{base}__fn{i}") };
        let linkage = if i == 0 || lambdas_exported { Linkage::Export } else { Linkage::Local };
        let sig = if i == 0 { &entry_sig } else { &uniform_sig };
        fn_ids.push(module.declare_function(&name, linkage, sig).expect("declare function"));
    }

    // The exported static closure representing the definition as a value.
    let closure_data = module
        .declare_data(&closure_symbol(namer, lowered.def), Linkage::Export, true, false)
        .expect("declare closure data");

    // A non-capturing lifted lambda needs no per-activation environment, so it
    // shares one immortal static closure (like a top-level function's value form)
    // rather than allocating a cell at every `MakeClosure`. Declare that data
    // symbol for each such lambda (exported so the definition's reuse entry, a
    // separate object, can reference the same cell; defined below once the bodies
    // are built). A capturing lambda — and the entry (index 0) — is `None`.
    let lambda_closures = lambda_closure_data(module, lowered, &base, Linkage::Export);

    // Build each function body into its own (uncompiled) context.
    for (i, f) in lowered.fns.iter().enumerate() {
        // Seed the entry facts only for the entry function (`fn0`), whose
        // parameters are the definition's source parameters (offset 0).
        let seed = (i == 0).then_some((&entry_facts, 0usize));
        let ctx = build_fn(
            module,
            f,
            lowered,
            namer,
            arity_of,
            signature_of,
            borrows_of,
            &abi,
            &fn_ids,
            &lambda_closures,
            &base,
            i,
            bce,
            seed,
        );
        jobs.push((fn_ids[i], ctx));
    }

    // Define each non-capturing lambda's immortal static closure, now that its
    // code symbol is built: `{ rc = IMMORTAL, &CLOSURE_DESC, size, code, arity,
    // env_count = 0 }` — the same shape as a definition's value closure.
    for (i, data) in lambda_closures.iter().enumerate() {
        if let Some(data) = data {
            define_static_closure(module, *data, fn_ids[i], lowered.fns[i].params.len() as u64);
        }
    }

    // The static closure (the first-class value form, reached via `apply_n`) must
    // use the uniform all-owned, all-boxed ABI. When the entry is a register entry,
    // borrows parameters, or uses the unboxed-float ABI (raw-bits float
    // parameters/result), point the closure at a wrapper that bridges to the entry
    // — marshalling registers, unboxing boxed float arguments, releasing borrowed
    // arguments, and boxing a float result — while direct callers call the
    // (specialized) entry symbol.
    let closure_code = if abi.register_abi || lowered.borrows_any() || !abi.is_uniform() {
        let wrapper = module
            .declare_function(&format!("{base}__owned"), Linkage::Local, &uniform_sig)
            .expect("declare wrapper");
        let ctx =
            build_owned_wrapper(module, fn_ids[0], &lowered.entry_borrowed, &abi, arity, &base);
        jobs.push((wrapper, ctx));
        wrapper
    } else {
        fn_ids[0]
    };
    define_static_closure(module, closure_data, closure_code, arity as u64);
}

/// Declares and builds a definition's token-taking specialized entry
/// (`{base}__reuse`), pushing its uncompiled body onto `jobs`. A no-op for a
/// definition that accepts no forwarded tokens (no [`LoweredDef::reuse_entry`]).
///
/// The entry's calling convention prepends `k` reuse-token registers to the
/// primary entry's value parameters (`fn(env, t0, …, a0, …)`); its body is the
/// forwarded primary body with those tokens threaded into its leftover sinks (set
/// by reference counting). Emitted separately from [`build_def`] so the per-
/// definition primary object stays a pure function of the definition while the
/// driver links a reuse entry only where a caller actually forwards to it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_reuse_object<M: Module>(
    module: &mut M,
    lowered: &LoweredDef,
    namer: &dyn Fn(DefId) -> String,
    arity_of: &dyn Fn(DefId) -> usize,
    signature_of: &dyn Fn(DefId) -> FnAbi,
    borrows_of: &dyn Fn(DefId) -> Vec<bool>,
    bce: &Bce,
    jobs: &mut Vec<(FuncId, Context)>,
) {
    let Some(reuse_entry) = &lowered.reuse_entry else { return };
    let base = namer(lowered.def);
    let abi = signature_of(lowered.def);
    let source_arity = lowered.entry().params.len();
    let tokens = reuse_entry.params.len().saturating_sub(source_arity);
    // The reuse entry runs the same body as the primary entry, so its source
    // parameters (after the leading reuse tokens) carry the same entry facts.
    let entry_facts = (bce.entry_of)(lowered.def);

    // The specialized ABI: `k` leading uniform (`i64`) token parameters, then the
    // primary entry's value-parameter representations; register-passing.
    let mut params = vec![Repr::Uniform; tokens];
    params.extend(abi.params.iter().cloned());
    let reuse_abi = FnAbi { params, ret: abi.ret.clone(), register_abi: true };

    let uniform_sig = code_signature(module);
    let entry_sig = reuse_entry_signature(module, tokens, source_arity, &abi);

    // The reuse entry is `fn0`; lifted lambdas it references are imported from the
    // primary object (same `{base}__fn{i}` symbols).
    let mut fn_ids = Vec::with_capacity(lowered.fns.len());
    fn_ids.push(
        module
            .declare_function(&reuse_symbol(namer, lowered.def), Linkage::Export, &entry_sig)
            .expect("declare reuse entry"),
    );
    for i in 1..lowered.fns.len() {
        fn_ids.push(
            module
                .declare_function(&format!("{base}__fn{i}"), Linkage::Import, &uniform_sig)
                .expect("declare lambda import"),
        );
    }

    // A non-capturing lambda's immortal static closure is defined in the primary
    // object; the reuse entry imports the same symbol (it shares one cell).
    let lambda_closures = lambda_closure_data(module, lowered, &base, Linkage::Import);

    // The reuse entry's own local data (string literals, scalar-bitmap descriptors)
    // must be named under a *distinct* prefix from the primary entry's: the two
    // objects are separate at link time (local symbols, no clash), but the in-process
    // JIT compiles both into one module, where `{base}__fn0__strN` would otherwise be
    // defined twice. The lambda *references* still use the primary `base` (imported
    // above), so only the locally-defined data is reprefixed.
    let local_base = reuse_symbol(namer, lowered.def);
    let ctx = build_fn(
        module,
        reuse_entry,
        lowered,
        namer,
        arity_of,
        signature_of,
        borrows_of,
        &reuse_abi,
        &fn_ids,
        &lambda_closures,
        &local_base,
        0,
        bce,
        Some((&entry_facts, tokens)),
    );
    jobs.push((fn_ids[0], ctx));
}

/// Block-based unbox of an owned `Int` value to a raw `i64`, releasing a box (the
/// bridging wrapper has no `Translator`, so this mirrors
/// [`Translator::unbox_int_to_raw`] on a bare builder).
fn wrapper_unbox_int_to_raw(builder: &mut FunctionBuilder, drop_ref: FuncRef, v: Value) -> Value {
    let imm_b = builder.create_block();
    let box_b = builder.create_block();
    let merge_b = builder.create_block();
    builder.append_block_param(merge_b, types::I64);
    let bit = builder.ins().band_imm(v, 1);
    builder.ins().brif(bit, imm_b, &[], box_b, &[]);

    builder.switch_to_block(imm_b);
    builder.seal_block(imm_b);
    let imm = builder.ins().sshr_imm(v, 1);
    builder.ins().jump(merge_b, &[imm.into()]);

    builder.switch_to_block(box_b);
    builder.seal_block(box_b);
    let off = i32::try_from(rt::INT_VALUE_OFFSET).expect("int value offset");
    let val = builder.ins().load(types::I64, MemFlags::trusted(), v, off);
    builder.ins().call(drop_ref, &[v]);
    builder.ins().jump(merge_b, &[val.into()]);

    builder.switch_to_block(merge_b);
    builder.seal_block(merge_b);
    builder.block_params(merge_b)[0]
}

/// Block-based tag/box of a raw `i64` to the uniform `Int` representation (mirrors
/// [`Translator::box_or_tag_int`] on a bare builder).
fn wrapper_box_or_tag_int(
    builder: &mut FunctionBuilder,
    box_int_ref: FuncRef,
    raw: Value,
) -> Value {
    let box_b = builder.create_block();
    let merge_b = builder.create_block();
    builder.append_block_param(merge_b, types::I64);
    let (shifted, overflow) = builder.ins().sadd_overflow(raw, raw);
    let tagged = builder.ins().bor_imm(shifted, 1);
    builder.ins().brif(overflow, box_b, &[], merge_b, &[tagged.into()]);

    builder.switch_to_block(box_b);
    builder.seal_block(box_b);
    let call = builder.ins().call(box_int_ref, &[raw]);
    let boxed = builder.inst_results(call)[0];
    builder.ins().jump(merge_b, &[boxed.into()]);

    builder.switch_to_block(merge_b);
    builder.seal_block(merge_b);
    builder.block_params(merge_b)[0]
}

/// Tests the actual descriptor of a data cell. Slots beyond the bitmap's width
/// are uniform; masking a shift count alone would incorrectly wrap those slots.
fn data_slot_is_scalar(
    builder: &mut FunctionBuilder,
    base: Value,
    slot: Value,
    compact: Option<bool>,
) -> Value {
    let header = builder.ins().atomic_load(types::I64, MemFlags::trusted(), base);
    let packed_bitmap = |builder: &mut FunctionBuilder| {
        let bits = builder.ins().ushr_imm(header, rt::COMPACT_SCALARS_SHIFT as i64);
        builder.ins().band_imm(bits, 255)
    };
    let legacy_bitmap = |builder: &mut FunctionBuilder| {
        let desc =
            builder.ins().load(types::I64, MemFlags::trusted(), base, rt::DESC_OFFSET as i32);
        builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            desc,
            std::mem::offset_of!(rt::Descriptor, scalar_bitmap) as i32,
        )
    };
    let bitmap = match compact {
        Some(true) => packed_bitmap(builder),
        Some(false) => legacy_bitmap(builder),
        None => {
            let packed = builder.create_block();
            let legacy = builder.create_block();
            let done = builder.create_block();
            builder.append_block_param(done, types::I64);
            let is_packed = builder.ins().icmp_imm(IntCC::SignedLessThan, header, 0);
            builder.ins().brif(is_packed, packed, &[], legacy, &[]);
            builder.switch_to_block(packed);
            builder.seal_block(packed);
            let bits = packed_bitmap(builder);
            builder.ins().jump(done, &[bits.into()]);
            builder.switch_to_block(legacy);
            builder.seal_block(legacy);
            let bits = legacy_bitmap(builder);
            builder.ins().jump(done, &[bits.into()]);
            builder.switch_to_block(done);
            builder.seal_block(done);
            builder.block_params(done)[0]
        }
    };
    let shifted = builder.ins().ushr(bitmap, slot);
    let bit = builder.ins().band_imm(shifted, 1);
    let scalar = builder.ins().icmp_imm(IntCC::NotEqual, bit, 0);
    let represented = builder.ins().icmp_imm(IntCC::UnsignedLessThan, slot, 64);
    builder.ins().band(scalar, represented)
}

fn data_fields_base(builder: &mut FunctionBuilder, base: Value, known: Option<usize>) -> Value {
    let offset = if let Some(offset) = known {
        builder.ins().iconst(types::I64, offset as i64)
    } else {
        let word = builder.ins().atomic_load(types::I64, MemFlags::trusted(), base);
        let compact = builder.ins().icmp_imm(IntCC::SignedLessThan, word, 0);
        let small = builder.ins().iconst(types::I64, rt::COMPACT_FIELDS_OFFSET as i64);
        let large = builder.ins().iconst(types::I64, rt::DATA_FIELDS_OFFSET as i64);
        builder.ins().select(compact, small, large)
    };
    builder.ins().iadd(base, offset)
}

/// Borrows a logical Float field from either a raw slot or a boxed Float slot.
/// Shared by ordinary projections, SROA boundaries, and first-class wrappers.
fn borrow_float_field(
    builder: &mut FunctionBuilder,
    base: Value,
    slot: Value,
    known_scalar: Option<bool>,
    known_offset: Option<usize>,
) -> Value {
    let offset = builder.ins().imul_imm(slot, 8);
    let fields = data_fields_base(builder, base, known_offset);
    let address = builder.ins().iadd(fields, offset);
    let word = builder.ins().load(types::I64, MemFlags::trusted(), address, 0);
    let bits = match known_scalar {
        Some(true) => word,
        Some(false) => {
            builder.ins().load(types::I64, MemFlags::trusted(), word, rt::FLOAT_VALUE_OFFSET as i32)
        }
        None => {
            let scalar = data_slot_is_scalar(
                builder,
                base,
                slot,
                known_offset.map(|o| o == rt::COMPACT_FIELDS_OFFSET),
            );
            let boxed_b = builder.create_block();
            let done_b = builder.create_block();
            builder.append_block_param(done_b, types::I64);
            builder.ins().brif(scalar, done_b, &[word.into()], boxed_b, &[]);
            builder.switch_to_block(boxed_b);
            builder.seal_block(boxed_b);
            let bits = builder.ins().load(
                types::I64,
                MemFlags::trusted(),
                word,
                rt::FLOAT_VALUE_OFFSET as i32,
            );
            builder.ins().jump(done_b, &[bits.into()]);
            builder.switch_to_block(done_b);
            builder.seal_block(done_b);
            builder.block_params(done_b)[0]
        }
    };
    builder.ins().bitcast(types::F64, MemFlags::new(), bits)
}

/// Builds the uniform-ABI wrapper bridging the static-closure / `apply_n` path
/// (all arguments boxed and owned, in the `args` array) to a specialized entry,
/// then drops the borrowed (non-unboxed) arguments the entry left untouched and
/// re-boxes/tags an unboxed result.
///
/// For a **register** entry it loads each boxed/tagged argument and passes it in a
/// register — a scalar float unboxed to an `f64` and a monomorphic int untagged to
/// a raw `i64` (both releasing any box), every other argument the word itself — and
/// calls `entry(env, a0, …)`, boxing/tagging an unboxed-float/int result back to
/// the uniform word. For a **uniform** entry (a row-polymorphic or nullary
/// definition that still has an unboxed-float slot — ints stay tagged on the
/// uniform ABI) it passes the argument array, replacing each unboxed-float slot
/// with the box's raw bits in a fresh array (releasing the box). Returns the
/// uncompiled context (the caller compiles and defines it).
fn build_owned_wrapper<M: Module>(
    module: &mut M,
    entry: FuncId,
    borrowed: &[bool],
    abi: &FnAbi,
    arity: usize,
    base: &str,
) -> Context {
    let entry_sig = entry_signature(module, arity, abi);
    let mut ctx = module.make_context();
    ctx.func.signature = code_signature(module);
    let mut fbcx = FunctionBuilderContext::new();
    {
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fbcx);
        let block = builder.create_block();
        builder.append_block_params_for_function_params(block);
        builder.switch_to_block(block);
        builder.seal_block(block);
        let env = builder.block_params(block)[0];
        let args = builder.block_params(block)[1];

        let mut drop_sig = module.make_signature();
        drop_sig.params.push(AbiParam::new(types::I64));
        let drop_id =
            module.declare_function("fai_drop", Linkage::Import, &drop_sig).expect("declare drop");
        let drop_ref = module.declare_func_in_func(drop_id, builder.func);
        let float_off = i32::try_from(rt::FLOAT_VALUE_OFFSET).expect("float value offset");
        let entry_ref = module.declare_func_in_func(entry, builder.func);

        // Niche values the wrapper converted for a borrowed niche parameter; the
        // entry borrows them, so the wrapper drops them after the call.
        let mut lent_niche: Vec<Value> = Vec::new();
        let spread_ret = abi.spread_return().map(<[_]>::len);
        let results = if abi.register_abi {
            // Register entry: load each boxed/tagged argument and pass it in a
            // register — a scalar float unboxed to `f64`, a monomorphic int untagged
            // to a raw `i64` (both releasing any box), a spread aggregate exploded
            // into its component `f64` registers, else the word.
            let mut call_args = Vec::with_capacity(arity + 1);
            call_args.push(env);
            for i in 0..arity {
                let offset = i32::try_from(i * 8).expect("arg offset");
                let orig = builder.ins().load(types::I64, MemFlags::trusted(), args, offset);
                if let Some(reprs) = abi.spread_param(i) {
                    // Decode each physical field layout before passing its `f64`,
                    // then release the owned aggregate and any boxed fields.
                    for j in 0..reprs.len() {
                        let slot = builder.ins().iconst(types::I64, j as i64);
                        let f = borrow_float_field(
                            &mut builder,
                            orig,
                            slot,
                            None,
                            Some(rt::COMPACT_FIELDS_OFFSET),
                        );
                        call_args.push(f);
                    }
                    builder.ins().call(drop_ref, &[orig]);
                    continue;
                }
                let v = if abi.float_param(i) {
                    let bits = builder.ins().load(types::I64, MemFlags::trusted(), orig, float_off);
                    builder.ins().call(drop_ref, &[orig]);
                    builder.ins().bitcast(types::F64, MemFlags::new(), bits)
                } else if abi.int_param(i) {
                    wrapper_unbox_int_to_raw(&mut builder, drop_ref, orig)
                } else if let Some(k) = abi.niche_param(i) {
                    // Convert the standard `Option` argument to the niche encoding the
                    // register entry expects. A borrowed niche parameter's converted
                    // value is owned by the wrapper and dropped after the call.
                    let v = wrapper_std_to_niche(module, &mut builder, k, orig);
                    if borrowed.get(i).copied().unwrap_or(false) {
                        lent_niche.push(v);
                    }
                    v
                } else {
                    orig
                };
                call_args.push(v);
            }
            // The entry signature was rebuilt above; declare the call against it so a
            // multi-result spread return reads all components.
            let _ = &entry_sig;
            let call = builder.ins().call(entry_ref, &call_args);
            builder.inst_results(call).to_vec()
        } else {
            // Uniform entry: pass the argument array. For unboxed-float parameters,
            // replace the boxed argument with its raw bits in a fresh array and
            // release the box; other slots pass through.
            let entry_args = if abi.any_float_param() {
                let size = u32::try_from(arity * 8).expect("array size");
                let slot = builder.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    size,
                    3,
                ));
                for i in 0..arity {
                    let offset = i32::try_from(i * 8).expect("arg offset");
                    let orig = builder.ins().load(types::I64, MemFlags::trusted(), args, offset);
                    let v = if abi.float_param(i) {
                        let bits =
                            builder.ins().load(types::I64, MemFlags::trusted(), orig, float_off);
                        builder.ins().call(drop_ref, &[orig]);
                        bits
                    } else {
                        orig
                    };
                    builder.ins().stack_store(v, slot, offset);
                }
                builder.ins().stack_addr(types::I64, slot, 0)
            } else {
                args
            };
            let call = builder.ins().call(entry_ref, &[env, entry_args]);
            builder.inst_results(call).to_vec()
        };
        let mut result = results[0];

        // Drop the borrowed arguments the entry left untouched; an unboxed-float,
        // untagged-int, niche, or spread argument was already released above / is
        // dropped via `lent_niche`.
        for (i, &borrowed) in borrowed.iter().enumerate() {
            if borrowed
                && !abi.float_param(i)
                && !abi.int_param(i)
                && abi.niche_param(i).is_none()
                && abi.spread_param(i).is_none()
            {
                let offset = i32::try_from(i * 8).expect("arg offset");
                let v = builder.ins().load(types::I64, MemFlags::trusted(), args, offset);
                builder.ins().call(drop_ref, &[v]);
            }
        }
        for v in lent_niche {
            builder.ins().call(drop_ref, &[v]);
        }

        // Reassemble a spread result for the uniform first-class boundary. Float
        // components occupy raw slots; an Int is tagged and uniform state moves in.
        if let Some(widths) = abi.tagged_result() {
            result = box_tagged_result(module, &mut builder, widths, &results);
        } else if let Some(n) = spread_ret {
            let size = u32::try_from(n * 8).expect("array size");
            let slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                size,
                3,
            ));
            let mut scalars = 0;
            for (j, &c) in results.iter().take(n).enumerate() {
                let bits = match &abi.spread_return().expect("spread result")[j] {
                    Repr::ScalarFloat => {
                        scalars |= 1u64 << j;
                        builder.ins().bitcast(types::I64, MemFlags::new(), c)
                    }
                    Repr::ScalarInt => {
                        let mut sig = module.make_signature();
                        sig.params.push(AbiParam::new(types::I64));
                        sig.returns.push(AbiParam::new(types::I64));
                        let id = module
                            .declare_function("fai_box_int", Linkage::Import, &sig)
                            .expect("integer box");
                        let function = module.declare_func_in_func(id, builder.func);
                        wrapper_box_or_tag_int(&mut builder, function, c)
                    }
                    _ => c,
                };
                builder.ins().stack_store(bits, slot, i32::try_from(j * 8).expect("slot offset"));
            }
            let ptr = builder.ins().stack_addr(types::I64, slot, 0);
            let desc = wrapper_descriptor(module, &mut builder, base, scalars);
            let tag = builder.ins().iconst(types::I64, 0);
            let count = builder.ins().iconst(types::I64, n as i64);
            let mut sig = module.make_signature();
            for _ in 0..4 {
                sig.params.push(AbiParam::new(types::I64));
            }
            sig.returns.push(AbiParam::new(types::I64));
            let id = module
                .declare_function("fai_make_data_scalar", Linkage::Import, &sig)
                .expect("declare make_data_scalar");
            let fref = module.declare_func_in_func(id, builder.func);
            let call = builder.ins().call(fref, &[desc, tag, count, ptr]);
            result = builder.inst_results(call)[0];
        }

        // Box a float result back into the uniform representation: a register entry
        // returns an `f64`, a uniform entry returns its raw bits.
        if abi.float_return() {
            let bits = if abi.register_abi {
                builder.ins().bitcast(types::I64, MemFlags::new(), result)
            } else {
                result
            };
            let mut box_sig = module.make_signature();
            box_sig.params.push(AbiParam::new(types::I64));
            box_sig.returns.push(AbiParam::new(types::I64));
            let box_id = module
                .declare_function("fai_box_float", Linkage::Import, &box_sig)
                .expect("declare box float");
            let box_ref = module.declare_func_in_func(box_id, builder.func);
            let boxed = builder.ins().call(box_ref, &[bits]);
            result = builder.inst_results(boxed)[0];
        }

        // Tag/box a raw int result (a register int entry returns it untagged) back
        // into the uniform representation. Only the register ABI carries raw ints.
        if abi.int_return() {
            let mut box_sig = module.make_signature();
            box_sig.params.push(AbiParam::new(types::I64));
            box_sig.returns.push(AbiParam::new(types::I64));
            let box_id = module
                .declare_function("fai_box_int", Linkage::Import, &box_sig)
                .expect("declare box int");
            let box_int_ref = module.declare_func_in_func(box_id, builder.func);
            result = wrapper_box_or_tag_int(&mut builder, box_int_ref, result);
        }

        // Convert a niche result (a register entry returns the wrapper-free encoding)
        // back to the standard `Option` for the uniform first-class result.
        if let Some(k) = abi.niche_return() {
            result = wrapper_niche_to_std(module, &mut builder, k, result);
        }

        builder.ins().return_(&[result]);
        builder.finalize();
    }
    ctx
}

/// Emits a per-shape data descriptor `{ kind = Data, scalar_bitmap, name = null }`
/// for the first-class wrapper (the bare-builder peer of
/// [`Translator::data_descriptor`]; a distinct symbol from the entry's, but with
/// the same content, since the runtime dispatches on content, not address).
fn wrapper_descriptor<M: Module>(
    module: &mut M,
    builder: &mut FunctionBuilder,
    base: &str,
    bitmap: u64,
) -> Value {
    let name = format!("{base}__owned__desc{bitmap}");
    let id = module.declare_data(&name, Linkage::Local, false, false).expect("declare descriptor");
    let mut bytes = vec![0u8; 32];
    bytes[0..8].copy_from_slice(&rt::KIND_DATA.to_le_bytes());
    bytes[8..16].copy_from_slice(&bitmap.to_le_bytes());
    let mut desc = DataDescription::new();
    desc.define(bytes.into_boxed_slice());
    desc.set_align(8);
    module.define_data(id, &desc).expect("define descriptor");
    let gv = module.declare_data_in_func(id, builder.func);
    let ptr = module.target_config().pointer_type();
    builder.ins().symbol_value(ptr, gv)
}

/// Reconstitutes a tag-plus-payload Result at a uniform value boundary.
fn box_tagged_result<M: Module>(
    module: &mut M,
    builder: &mut FunctionBuilder,
    widths: [u8; 2],
    components: &[Value],
) -> Value {
    fn construct<M: Module>(
        module: &mut M,
        builder: &mut FunctionBuilder,
        symbol: &str,
        args: &[Value],
    ) -> Value {
        let mut signature = module.make_signature();
        signature.params.resize(args.len(), AbiParam::new(types::I64));
        signature.returns.push(AbiParam::new(types::I64));
        let id =
            module.declare_function(symbol, Linkage::Import, &signature).expect("data constructor");
        let function = module.declare_func_in_func(id, builder.func);
        let call = builder.ins().call(function, args);
        builder.inst_results(call)[0]
    }

    fn cell<M: Module>(
        module: &mut M,
        builder: &mut FunctionBuilder,
        tag: Value,
        fields: &[Value],
    ) -> Value {
        // A Result has a raw 0/1 tag. A split tuple or record has tag zero.
        // Both carry owned uniform words, including boxed full-width Ints.
        if let Some(entry) = compact_constructor(fields.len(), false)
            && let Some(shape) = rt::compact_data_metadata(0, fields.len(), 0)
        {
            let bits = builder.ins().ishl_imm(tag, i64::from(rt::COMPACT_TAG_SHIFT));
            let header = builder.ins().bor_imm(bits, (shape | 1) as i64);
            let mut args = [header; 5];
            args[1..=fields.len()].copy_from_slice(fields);
            return construct(module, builder, entry, &args[..=fields.len()]);
        }
        let slot = builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            (fields.len() * 8) as u32,
            3,
        ));
        for (index, &field) in fields.iter().enumerate() {
            builder.ins().stack_store(field, slot, (index * 8) as i32);
        }
        let pointer = builder.ins().stack_addr(types::I64, slot, 0);
        let count = builder.ins().iconst(types::I64, fields.len() as i64);
        construct(module, builder, "fai_make_data", &[tag, count, pointer])
    }
    if widths == [0, 0] {
        return cell(module, builder, components[0], &components[1..2]);
    }
    let ok = builder.create_block();
    let error = builder.create_block();
    let done = builder.create_block();
    builder.append_block_param(done, types::I64);
    builder.ins().brif(components[0], error, &[], ok, &[]);
    for (tag, block) in [ok, error].into_iter().enumerate() {
        builder.switch_to_block(block);
        builder.seal_block(block);
        let payload = if widths[tag] == 0 {
            components[1]
        } else {
            let zero = builder.ins().iconst(types::I64, 0);
            cell(module, builder, zero, &components[1..=usize::from(widths[tag])])
        };
        let tag = builder.ins().iconst(types::I64, tag as i64);
        let result = cell(module, builder, tag, &[payload]);
        builder.ins().jump(done, &[result.into()]);
    }
    builder.switch_to_block(done);
    builder.seal_block(done);
    builder.block_params(done)[0]
}

/// Calls a one-argument, one-result runtime conversion `name` on `v` in the bare
/// (no-`Translator`) wrapper builder.
fn wrapper_convert<M: Module>(
    module: &mut M,
    builder: &mut FunctionBuilder,
    name: &str,
    v: Value,
) -> Value {
    let mut sig = module.make_signature();
    sig.params.push(AbiParam::new(types::I64));
    sig.returns.push(AbiParam::new(types::I64));
    let id = module.declare_function(name, Linkage::Import, &sig).expect("declare conversion");
    let r = module.declare_func_in_func(id, builder.func);
    let call = builder.ins().call(r, &[v]);
    builder.inst_results(call)[0]
}

/// Converts a standard `Option` to the niche representation of scheme `k` in the
/// wrapper.
fn wrapper_std_to_niche<M: Module>(
    module: &mut M,
    builder: &mut FunctionBuilder,
    k: NicheKind,
    v: Value,
) -> Value {
    match k {
        NicheKind::A => wrapper_convert(module, builder, "fai_std_to_niche_a", v),
        NicheKind::B => wrapper_convert(module, builder, "fai_std_to_niche_b", v),
    }
}

/// Converts a niche `Option` of scheme `k` back to the standard representation in
/// the wrapper.
fn wrapper_niche_to_std<M: Module>(
    module: &mut M,
    builder: &mut FunctionBuilder,
    k: NicheKind,
    v: Value,
) -> Value {
    match k {
        NicheKind::A => wrapper_convert(module, builder, "fai_niche_a_to_std", v),
        NicheKind::B => wrapper_convert(module, builder, "fai_niche_b_to_std", v),
    }
}

/// The uniform calling convention `fn(env, args) -> i64`: every lifted lambda and
/// every non-direct-callable entry (row-polymorphic or nullary), and the
/// first-class wrapper. Direct-callable entries use [`entry_signature`] instead.
fn code_signature<M: Module>(module: &M) -> cranelift_codegen::ir::Signature {
    let mut sig = module.make_signature();
    sig.params.push(AbiParam::new(types::I64)); // env
    sig.params.push(AbiParam::new(types::I64)); // args
    sig.returns.push(AbiParam::new(types::I64));
    sig
}

/// The calling convention of a definition's entry. A **direct-callable**
/// definition (`abi.register_abi`) passes its value arguments in registers:
/// `fn(env, a0, …, aN) -> ret`, each parameter an `f64` for a scalar `Float` else
/// the uniform `i64` word, and the result likewise. Every other entry keeps the
/// uniform [`code_signature`]. `arity` is the runtime parameter count.
fn entry_signature<M: Module>(
    module: &M,
    arity: usize,
    abi: &FnAbi,
) -> cranelift_codegen::ir::Signature {
    if !abi.register_abi {
        return code_signature(module);
    }
    let mut sig = direct_signature(module, abi);
    sig.params.push(AbiParam::new(types::I64)); // env (unused: a top-level entry captures nothing)
    // One parameter group per runtime parameter (a spread aggregate is N `f64`s);
    // a parameter beyond the ABI's reprs (a body with more parameters than the
    // signature's arrows) is a uniform word, matching the binding loop.
    for i in 0..arity {
        let r = abi.params.get(i).cloned().unwrap_or(Repr::Uniform);
        for t in repr_types(&r) {
            sig.params.push(AbiParam::new(t));
        }
    }
    for t in repr_types(&abi.ret) {
        sig.returns.push(AbiParam::new(t));
    }
    sig
}

/// The Cranelift register type(s) a parameter/result representation occupies: a
/// scalar `Float` is one `f64`; a **spread** float aggregate is N `f64`s (a
/// multi-register parameter / multi-result return); every other representation is
/// one `i64` word.
fn repr_types(r: &Repr) -> Vec<types::Type> {
    match r {
        Repr::ScalarFloat => vec![types::F64],
        Repr::Spread(components) => components.iter().flat_map(repr_types).collect(),
        Repr::TaggedResult(widths) => {
            vec![types::I64; 1 + usize::from(widths[0].max(widths[1]).max(1))]
        }
        Repr::Uniform | Repr::ScalarInt | Repr::Niche(_) => vec![types::I64],
    }
}

/// The calling convention of a token-taking specialized entry: `fn(env, t0, …,
/// t_{k-1}, a0, …, aN) -> ret`, where each `t` is an `i64` reuse token and the
/// `a`/`ret` follow the primary entry's `abi` (a scalar `Float` in an `f64`
/// register). Built identically by the callee (defining `{base}__reuse`) and a
/// forwarding caller, so both agree on the signature from the slot count and the
/// callee's ABI.
fn reuse_entry_signature<M: Module>(
    module: &M,
    tokens: usize,
    source_arity: usize,
    abi: &FnAbi,
) -> cranelift_codegen::ir::Signature {
    let mut sig = direct_signature(module, abi);
    sig.params.push(AbiParam::new(types::I64)); // env (unused: captures nothing)
    for _ in 0..tokens {
        sig.params.push(AbiParam::new(types::I64)); // a reuse token (raw i64)
    }
    for i in 0..source_arity {
        let r = abi.params.get(i).cloned().unwrap_or(Repr::Uniform);
        for t in repr_types(&r) {
            sig.params.push(AbiParam::new(t));
        }
    }
    for t in repr_types(&abi.ret) {
        sig.returns.push(AbiParam::new(t));
    }
    sig
}

/// A wide aggregate result uses Cranelift's private return-register convention.
/// Uniform wrappers and native runtime calls keep their platform C ABI.
fn direct_signature<M: Module>(module: &M, abi: &FnAbi) -> cranelift_codegen::ir::Signature {
    let mut signature = module.make_signature();
    if cfg!(target_arch = "x86_64")
        && abi.spread_return().is_some_and(|r| r.len() > fai_core::ir::max_spread_return())
    {
        signature.call_conv = cranelift_codegen::isa::CallConv::Tail;
    }
    signature
}

/// Finds an exactly returned spread self-call without unbounded tree analysis.
fn has_spread_self_tail(
    e: &CExpr,
    def: DefId,
    arity: usize,
    count: usize,
    budget: &mut usize,
) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    if let ExprKind::LetMany { locals, value, body } = &e.kind
        && locals.len() == count
        && let ExprKind::Spread { components } = &body.kind
        && components.len() == count
        && components.iter().zip(locals).all(|(component, local)| matches!(component.kind, ExprKind::Local(value) if value == *local))
        && let ExprKind::App { func, args, reuse, .. } = &value.kind
        && matches!(func.kind, ExprKind::Global(target) if target == def)
        && args.len() == arity && reuse.is_empty()
    {
        return true;
    }
    match &e.kind {
        ExprKind::If { then, els, .. } => {
            has_spread_self_tail(then, def, arity, count, budget)
                || has_spread_self_tail(els, def, arity, count, budget)
        }
        ExprKind::Let { body, .. }
        | ExprKind::LetMany { body, .. }
        | ExprKind::Reset { body, .. }
        | ExprKind::FreeReuse { body, .. }
        | ExprKind::Dup { body, .. }
        | ExprKind::Drop { body, .. } => has_spread_self_tail(body, def, arity, count, budget),
        _ => false,
    }
}

/// A uniform leaf can keep its once-used Int parameters tagged through one op.
fn tagged_int_leaf(function: &CoreFn) -> bool {
    if !function.captures.is_empty() || !(1..=2).contains(&function.params.len()) {
        return false;
    }
    let ExprKind::Prim { op: Prim::IntAdd | Prim::IntSub, args } = &function.body.kind else {
        return false;
    };
    args.len() == 2
        && args.iter().all(|arg| match arg.kind {
            ExprKind::Local(local) => function.params.contains(&local) && arg.ty == Ty::int(),
            ExprKind::Lit(Lit::Int(_)) => true,
            _ => false,
        })
        && function.params.iter().all(|param| {
            args.iter()
                .filter(|arg| matches!(arg.kind, ExprKind::Local(local) if local == *param))
                .count()
                == 1
        })
}

/// Builds one function's Cranelift IR into a fresh, **uncompiled** context. The
/// build mutates `module` (declaring callees, runtime imports, and string data),
/// so it is serial; the caller compiles the returned context.
#[allow(clippy::too_many_arguments)]
fn build_fn<M: Module>(
    module: &mut M,
    core_fn: &CoreFn,
    lowered: &LoweredDef,
    namer: &dyn Fn(DefId) -> String,
    arity_of: &dyn Fn(DefId) -> usize,
    signature_of: &dyn Fn(DefId) -> FnAbi,
    borrows_of: &dyn Fn(DefId) -> Vec<bool>,
    abi: &FnAbi,
    fn_ids: &[FuncId],
    lambda_closures: &[Option<DataId>],
    base: &str,
    fn_index: usize,
    bce: &Bce,
    entry_seed: Option<(&BoundSig, usize)>,
) -> Context {
    let mut ctx = module.make_context();
    // The register ABI applies only to the entry (`fn0`) of a direct-callable
    // definition; lifted lambdas are reached through `apply_n` with the uniform ABI.
    let is_entry = fn_index == 0;
    let register_entry = is_entry && abi.register_abi;
    ctx.func.signature = if is_entry {
        entry_signature(module, core_fn.params.len(), abi)
    } else {
        code_signature(module)
    };
    let mut fbcx = FunctionBuilderContext::new();

    {
        let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fbcx);
        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);
        builder.seal_block(entry);
        let env = builder.block_params(entry)[0];
        // A register entry's value parameters follow `env` in registers; a uniform
        // function reads them from the `args` array (the second block parameter). A
        // spread parameter occupies several consecutive registers, so all registers
        // after `env` are collected and walked per the ABI below.
        let reg_params: Vec<Value> =
            if register_entry { builder.block_params(entry)[1..].to_vec() } else { Vec::new() };
        let args = if register_entry { env } else { builder.block_params(entry)[1] };

        let mut tr = Translator {
            module,
            builder,
            namer,
            arity_of,
            signature_of,
            borrows_of,
            fn_ids,
            lambda_closures,
            closure_locals: closure_local_funcs(&core_fn.body),
            lowered,
            base,
            fn_index,
            vars: FxHashMap::default(),
            var_tys: FxHashMap::default(),
            f64_locals: FxHashSet::default(),
            int_locals: FxHashSet::default(),
            raw_int_values: FxHashSet::default(),
            decimal_slot: None,
            immortal_values: FxHashMap::default(),
            bool_predicates: FxHashMap::default(),
            single_use_booleans: crate::boolean::single_uses(&core_fn.body),
            pending_booleans: FxHashMap::default(),
            boolean_copy_budget: crate::boolean::COPY_BUDGET,
            tag_sources: FxHashMap::default(),
            tag_tests: FxHashMap::default(),
            known_tags: FxHashMap::default(),
            niche_locals: FxHashMap::default(),
            standard_data_locals: FxHashSet::default(),
            niche_values: FxHashMap::default(),
            literal_none: FxHashSet::default(),
            tag_bit_values: FxHashMap::default(),
            remainder_masks: FxHashMap::default(),
            runtime: FxHashMap::default(),
            literal_counter: 0,
            descriptors: FxHashMap::default(),
            data_layouts: FxHashMap::default(),
            data_offsets: FxHashMap::default(),
            token_sizes: FxHashMap::default(),
            float_layout_versioned: false,
            unique_float_cells: FxHashSet::default(),
            borrowed_cursors: FxHashSet::default(),
            takeable_fields: crate::take_fields::collect(&core_fn.body),
            borrowed_projections: FxHashSet::default(),
            invariant_callback: None,
            spread_loop: None,
            unique_array_versioned: false,
            unique_array_locals: FxHashSet::default(),
            unique_string_versioned: false,
            unique_string_locals: FxHashSet::default(),
            borrowed_array_params: FxHashSet::default(),
            loop_ctx: None,
            result_slot: None,
            bounds: Bounds::new(),
            entry_bounds: Bounds::new(),
            result_facts_of: bce.result_of,
            bce_shadow: bce.shadow,
            concurrent: bce.concurrent,
            pool_heads_base: None,
            array_float_tag: FxHashMap::default(),
            array_tag_cacheable: false,
        };

        // Record each local's static type up front, so reference-count operations
        // on parameters and captures (not just `let`s) can be specialized.
        collect_local_types(&core_fn.body, &mut tr.var_tys);
        // Decide which locals are represented as an unboxed `f64` (see
        // `f64_locals`), so their Cranelift variables are typed `F64`. The entry's
        // raw-bits float parameters are unboxed by the ABI, so they are included
        // even when otherwise unobserved (e.g. an unused parameter).
        tr.collect_f64_locals(&core_fn.body);
        // Decide which locals are untagged raw `Int`s (see `int_locals`).
        tr.collect_int_locals(&core_fn.body);
        if !is_entry && tagged_int_leaf(core_fn) {
            for param in &core_fn.params {
                tr.int_locals.remove(&param.index());
            }
        }
        // Decide which locals hold a niche `Option` (scrutinees, plus everything a
        // niche value propagates to; see `niche_locals`). The entry's niche
        // parameters seed the propagation so a forwarded niche parameter is not
        // reverted to standard at entry; a lifted lambda (uniform ABI) has none.
        let param_niche: Vec<(usize, NicheKind)> = if is_entry {
            core_fn
                .params
                .iter()
                .enumerate()
                .filter_map(|(i, p)| abi.niche_param(i).map(|k| (p.index(), k)))
                .collect()
        } else {
            Vec::new()
        };
        tr.collect_niche_locals(&core_fn.body, &param_niche);
        if is_entry {
            // Reconcile the entry's parameters to its ABI. A scalar-`Float`
            // parameter is forced unboxed (its `F64` variable). An `Int` parameter
            // the register ABI passes untagged is forced raw; an int-typed parameter
            // the ABI passes tagged — offset evidence, or any int parameter of a
            // uniform entry (which keeps ints tagged) — is forced out, so its in-body
            // uses read the tagged word.
            for (i, &p) in core_fn.params.iter().enumerate() {
                if abi.float_param(i) {
                    tr.f64_locals.insert(p.index());
                }
                if abi.int_param(i) {
                    tr.int_locals.insert(p.index());
                } else if matches!(tr.var_ty(p), Some(Ty::Con(Con::Int))) {
                    tr.int_locals.remove(&p.index());
                }
                // A spread parameter's component locals are unboxed `f64`s, forced
                // in even if some component is unused (each must receive its
                // register); the aggregate slot `p` itself carries no value.
                if abi.spread_param(i).is_some()
                    && let Some(Some(locals)) = lowered.entry_spread_params.get(i)
                {
                    for &c in locals {
                        tr.f64_locals.insert(c.index());
                    }
                }
            }
        }

        if register_entry {
            // Register entry: parameters arrive in registers, already in their final
            // representation (an `f64` for a scalar float, a raw untagged word for an
            // `int_param`, else the boxed/tagged word). A spread parameter occupies
            // several consecutive registers, bound to its component locals. A
            // direct-callable (top-level) entry captures nothing.
            let mut reg = 0usize;
            for (i, &p) in core_fn.params.iter().enumerate() {
                if let Some(reprs) = abi.spread_param(i) {
                    let n = reprs.len();
                    if let Some(Some(locals)) = lowered.entry_spread_params.get(i) {
                        for (j, &c) in locals.iter().enumerate() {
                            tr.define_var(c, reg_params[reg + j]);
                        }
                    }
                    reg += n;
                    continue;
                }
                let v = reg_params[reg];
                reg += 1;
                if abi.int_param(i) {
                    // The register value is already untagged; record it raw.
                    tr.mark_raw(v);
                }
                if let Some(k) = abi.niche_param(i) {
                    // The register value is already the niche encoding; record it so
                    // `define_var` keeps (or, for a non-scrutinee local, releases) it.
                    tr.mark_niche(v, k);
                }
                tr.define_var(p, v);
            }
            debug_assert!(core_fn.captures.is_empty(), "a register entry captures nothing");
        } else {
            // Uniform function: bind parameters from `args` and captures from `env`:
            //  - a uniform entry's raw-bits float parameter is reinterpreted to `f64`;
            //  - any other boxed-`Float` parameter arrives boxed and owned, so its
            //    box is released after its bits are read;
            //  - a raw-`Int` parameter (a lifted lambda whose body uses it as `Int`)
            //    arrives as an owned tagged/boxed word, unboxed to raw (box released);
            //  - a captured float/int is borrowed (the closure still owns the env).
            for (i, &p) in core_fn.params.iter().enumerate() {
                let raw = tr.load_slot(args, i);
                let v = if is_entry && abi.float_param(i) {
                    tr.i64_to_f64(raw)
                } else if tr.is_f64_local(p) {
                    tr.owning_unbox(raw)
                } else if tr.is_int_local(p) {
                    let r = tr.unbox_int_to_raw(raw);
                    tr.mark_raw(r)
                } else {
                    raw
                };
                tr.define_var(p, v);
            }
            for (i, &c) in core_fn.captures.iter().enumerate() {
                let raw = tr.load_slot(env, i);
                let v = if tr.is_f64_local(c) {
                    tr.borrowing_unbox(raw)
                } else if tr.is_int_local(c) {
                    let r = tr.borrow_unbox_int_to_raw(raw);
                    tr.mark_raw(r)
                } else {
                    raw
                };
                tr.define_var(c, v);
            }
        }

        if let Some((local, arity)) = crate::callback_plan::invariant(core_fn, &tr.var_tys) {
            let value = tr.use_var(local);
            let code = tr.callback_entry(value, arity);
            tr.invariant_callback = Some((local, arity, code));
        }

        if is_entry && lowered.reuse_entry.is_none() && !tr.concurrent {
            for (index, &param) in core_fn.params.iter().enumerate() {
                if lowered.entry_param_borrowed(index)
                    && tr.var_ty(param).and_then(array_elem).is_some()
                {
                    tr.borrowed_array_params.insert(param);
                }
            }
        }

        let retained_root = if is_entry
            && register_entry
            && !tr.concurrent
            && core_fn.params == lowered.entry().params
            && let Some(plan) = crate::data_cursor::plan(
                core_fn,
                &tr.var_tys,
                lowered.data_shapes.get(fn_index).map(Vec::as_slice).unwrap_or_default(),
                abi.niche_return().is_some(),
            ) {
            let value = tr.use_var(plan.root);
            let position =
                core_fn.params.iter().position(|p| *p == plan.root).expect("cursor parameter");
            let ty = tr.var_ty(plan.root).expect("typed search root").clone();
            tr.borrowed_cursors = plan.cursors;
            tr.borrowed_projections = plan.projections;
            (!lowered.entry_param_borrowed(position)).then_some((value, ty))
        } else {
            None
        };

        // Seed the bounds-check-elimination fact graph with this entry's inferred
        // facts (mapping each parameter index to its local), so dominating-guard and
        // arithmetic refinement in the body can prove indices in range. The seed is
        // present only for the entry function; the parameter offset skips any leading
        // reuse-token parameters of a specialized entry.
        if let Some((sig, offset)) = entry_seed
            && core_fn.params.len() >= offset
        {
            tr.bounds.seed_entry(sig, &core_fn.params[offset..]);
            tr.entry_bounds = tr.bounds.clone();
        }

        // For Array construction/growth or small-data construction in a tail loop,
        // fetch the thread's free-list heads once in the entry block (dominating the
        // whole body) so the inlined pooled allocation fast path reuses it with no
        // per-allocation call. The base is loop-invariant, so a hot allocation loop
        // pays one `fai_pool_heads` per activation rather than one per cell.
        // Skip the inlined pool fast path entirely in a concurrent program (a task
        // may migrate workers, so a base cached here would go stale): array
        // operations take the runtime calls instead (see `array_prim`).
        let uses_array_alloc = !tr.concurrent && body_uses_array_alloc(&core_fn.body);
        let loop_uses_data_alloc = !tr.concurrent
            && matches!(core_fn.body.kind, ExprKind::Join { .. } | ExprKind::HoleStart { .. })
            && body_uses_small_data_alloc(&core_fn.body);
        if uses_array_alloc || loop_uses_data_alloc {
            let heads = tr.runtime("fai_pool_heads", 0, true);
            let call = tr.builder.ins().call(heads, &[]);
            tr.pool_heads_base = Some(tr.builder.inst_results(call)[0]);
        }
        // A buffer's float self-tag (its descriptor word) is rewritten only by a
        // float `push`'s self-stamp, so a body that allocates or pushes no array
        // never re-tags one: a generic array's self-tag is then loop-invariant and
        // can be computed once instead of on every element touch. Precompute each
        // generic array parameter's self-tag here in the entry block (which
        // dominates the whole body), keyed by the parameter's value so the inline
        // accesses reuse it (see [`Self::array_float_tag`]). A tail loop reassigns
        // its parameters, so its loop-carried arrays are (also) handled per
        // iteration at the `Join` header (see [`Self::join`]).
        tr.array_tag_cacheable = !uses_array_alloc;
        if tr.array_tag_cacheable {
            for &p in &core_fn.params {
                if tr.var_ty(p).is_some_and(is_generic_array) {
                    let base = tr.use_var(p);
                    let tag = tr.array_is_float(base);
                    tr.array_float_tag.insert(base, tag);
                }
            }
        }

        // A spread (fixed-shape float aggregate) result is returned multi-value:
        // the body's tail produces N `f64` components, returned directly with no
        // heap cell (each tail of an `if` returns independently — no merge).
        if let Some(reprs) = abi.spread_return().filter(|_| register_entry) {
            let n = reprs.len();
            let header = if (!tr.concurrent
                || abi.tagged_result().is_some()
                || matches!(reprs, [Repr::Uniform, Repr::Uniform]))
                && core_fn.params == lowered.entry().params
                && has_spread_self_tail(
                    &core_fn.body,
                    lowered.def,
                    core_fn.params.len(),
                    n,
                    &mut 1024,
                ) {
                let header = tr.builder.create_block();
                tr.builder.ins().jump(header, &[]);
                tr.builder.switch_to_block(header);
                tr.spread_loop = Some(header);
                tr.array_float_tag.clear();
                tr.array_tag_cacheable = false;
                Some(header)
            } else {
                None
            };
            tr.spread_return_body(&core_fn.body, reprs);
            if let Some(header) = header {
                tr.builder.seal_block(header);
            }
            debug_assert!(tr.pending_booleans.is_empty());
            tr.builder.finalize();
            return ctx;
        }
        let result = tr.expr(&core_fn.body);
        debug_assert!(tr.pending_booleans.is_empty());
        // The entry returns: an `f64` register for a register float entry; a raw
        // untagged `i64` for a register int entry; raw float bits for a uniform float
        // entry; otherwise the uniform (boxed/tagged) word (which tags a raw int).
        let ret = if register_entry && abi.float_return() {
            tr.f64_return(result)
        } else if register_entry && abi.int_return() {
            tr.as_raw_int(result)
        } else if let Some(k) = abi.niche_return().filter(|_| register_entry) {
            // A niche return (register ABI only — the `abi` describes the *entry*, so
            // this must not touch a lifted lambda's uniform result) hands back the
            // wrapper-free encoding; keep it niche rather than boxing to standard.
            tr.ensure_niche(result, k)
        } else if is_entry && abi.float_return() {
            tr.raw_float_return(result)
        } else {
            tr.boxed_return(result)
        };
        if let Some((root, ty)) = retained_root {
            tr.drop_value(root, &ty);
        }
        tr.builder.ins().return_(&[ret]);
        tr.builder.finalize();
    }

    ctx
}

/// Maps each local bound directly to a `MakeClosure` to its lifted function — the
/// closures a saturated application can direct-call (see
/// [`Translator::closure_locals`]). Reference counting preserves the `let f =
/// MakeClosure …` binding, so this scan of the emit-ready body finds them all.
fn closure_local_funcs(body: &CExpr) -> FxHashMap<usize, fai_core::ir::FnId> {
    fn go(e: &CExpr, map: &mut FxHashMap<usize, fai_core::ir::FnId>) {
        match &e.kind {
            ExprKind::Let { local, value, body } => {
                if let ExprKind::MakeClosure { func, .. } = &value.kind {
                    map.insert(local.index(), *func);
                }
                go(value, map);
                go(body, map);
            }
            ExprKind::If { cond, then, els } => {
                go(cond, map);
                go(then, map);
                go(els, map);
            }
            ExprKind::App { func, args, .. } => {
                go(func, map);
                args.iter().for_each(|a| go(a, map));
            }
            ExprKind::Prim { args, .. }
            | ExprKind::Foreign { args, .. }
            | ExprKind::MakeData { args, .. }
            | ExprKind::Spread { components: args } => {
                args.iter().for_each(|a| go(a, map));
            }
            ExprKind::Recur { args } => args.iter().for_each(|a| go(a, map)),
            ExprKind::DataTag { base: b, .. } | ExprKind::DataField { base: b, .. } => go(b, map),
            ExprKind::Reset { value, body, .. } | ExprKind::LetMany { value, body, .. } => {
                go(value, map);
                go(body, map);
            }
            ExprKind::FreeReuse { body, .. }
            | ExprKind::Dup { body, .. }
            | ExprKind::Drop { body, .. }
            | ExprKind::Join { body, .. }
            | ExprKind::HoleStart { body, .. } => go(body, map),
            ExprKind::HoleFill { cell, .. } => go(cell, map),
            ExprKind::HoleClose { base, .. } => go(base, map),
            ExprKind::Lit(_)
            | ExprKind::Local(_)
            | ExprKind::Global(_)
            | ExprKind::MakeClosure { .. }
            | ExprKind::Error => {}
        }
    }
    let mut map = FxHashMap::default();
    go(body, &mut map);
    map
}

/// Declares the static-closure data symbol for each lifted function that captures
/// nothing, parallel to a definition's function list (`Some` ⇒ a non-capturing
/// lambda; the entry at index 0 and every capturing lambda are `None`). The
/// caller defines the `Some` entries with [`define_static_closure`] (the primary
/// object) or declares them `Import` (the reuse-entry object, which shares the
/// primary's cells).
fn lambda_closure_data<M: Module>(
    module: &mut M,
    lowered: &LoweredDef,
    base: &str,
    linkage: Linkage,
) -> Vec<Option<DataId>> {
    lowered
        .fns
        .iter()
        .enumerate()
        .map(|(i, f)| {
            (i != 0 && f.captures.is_empty()).then(|| {
                module
                    .declare_data(&format!("{base}__fn{i}__closure"), linkage, true, false)
                    .expect("declare lambda closure data")
            })
        })
        .collect()
}

/// Defines a definition's immortal static closure:
/// `{ rc = IMMORTAL, descriptor = &CLOSURE_DESC, size, code = &entry, arity, env_count = 0 }`.
fn define_static_closure<M: Module>(module: &mut M, data: DataId, entry: FuncId, arity: u64) {
    let size = rt::CLOSURE_ENV_OFFSET as u64;
    let mut bytes = vec![0u8; rt::CLOSURE_ENV_OFFSET];
    bytes[rt::RC_OFFSET..rt::RC_OFFSET + 8].copy_from_slice(&rt::IMMORTAL_RC.to_le_bytes());
    bytes[rt::SIZE_OFFSET..rt::SIZE_OFFSET + 8].copy_from_slice(&size.to_le_bytes());
    bytes[rt::CLOSURE_ARITY_OFFSET..rt::CLOSURE_ARITY_OFFSET + 8]
        .copy_from_slice(&arity.to_le_bytes());
    // env_count is already zero.

    let mut desc = DataDescription::new();
    desc.define(bytes.into_boxed_slice());
    desc.set_align(8); // a closure value is a tagged pointer; the low bits must be clear.
    // descriptor pointer (offset DESC_OFFSET) → FAI_CLOSURE_DESC.
    let desc_gv = declare_descriptor_in_data(module, &mut desc, "FAI_CLOSURE_DESC");
    desc.write_data_addr(rt::DESC_OFFSET as u32, desc_gv, 0);
    // code pointer (offset CLOSURE_CODE_OFFSET) → the entry function.
    let code_ref = module.declare_func_in_data(entry, &mut desc);
    desc.write_function_addr(rt::CLOSURE_CODE_OFFSET as u32, code_ref);

    module.define_data(data, &desc).expect("define closure data");
}

/// Declares an imported runtime descriptor as a data symbol referenceable from a
/// `DataDescription`.
fn declare_descriptor_in_data<M: Module>(
    module: &mut M,
    desc: &mut DataDescription,
    name: &str,
) -> cranelift_codegen::ir::GlobalValue {
    let id = module.declare_data(name, Linkage::Import, false, false).expect("declare descriptor");
    module.declare_data_in_data(id, desc)
}

/// Per-function translation state.
struct Translator<'a, M: Module> {
    /// Temporary decimal strings have disjoint lifetimes within this frame.
    decimal_slot: Option<StackSlot>,
    /// SSA values emitted as permanent literals or capture-free function cells.
    /// Unknown merges and loop parameters retain ordinary ownership operations.
    immortal_values: FxHashMap<Value, literals::Immortal>,
    module: &'a mut M,
    builder: FunctionBuilder<'a>,
    namer: &'a dyn Fn(DefId) -> String,
    arity_of: &'a dyn Fn(DefId) -> usize,
    signature_of: &'a dyn Fn(DefId) -> FnAbi,
    /// A callee's per-parameter borrow flags (its `entry_borrowed`). A borrowed
    /// parameter is lent by a direct caller and not dropped by the callee, so the
    /// caller drops a box it freshly created for a scalar argument after the call.
    borrows_of: &'a dyn Fn(DefId) -> Vec<bool>,
    fn_ids: &'a [FuncId],
    /// The static-closure data symbol for each lifted function that captures
    /// nothing (`Some` ⇒ non-capturing), parallel to [`Self::fn_ids`]. A
    /// non-capturing lambda needs no per-activation environment, so its
    /// `MakeClosure` references this shared immortal closure instead of allocating
    /// a cell. A capturing lambda (and the entry, index 0) is `None`.
    lambda_closures: &'a [Option<DataId>],
    /// Each local bound directly to a `MakeClosure`, mapped to its lifted function.
    /// A saturated application of such a local is a **direct call** to that lifted
    /// function (its environment read from the closure cell), skipping the runtime
    /// `apply_n` dispatch — the same machine call `apply_n` would make, minus the
    /// descriptor/arity checks and the indirect code pointer.
    closure_locals: FxHashMap<usize, fai_core::ir::FnId>,
    lowered: &'a LoweredDef,
    base: &'a str,
    fn_index: usize,
    vars: FxHashMap<usize, Variable>,
    /// Each local's static type, where known — collected up front (see
    /// [`collect_local_types`]) from every `Local` use and `let` binding, so
    /// parameters and captures are covered, not just `let`s. Used to specialize
    /// the inlined reference-count operations (immediate no-op, boxed leaf,
    /// fixed-shape cell, variable-shape data, or the runtime fallback).
    var_tys: FxHashMap<usize, Ty>,
    /// Locals represented as an **unboxed** `f64` (Cranelift `F64` variables)
    /// rather than a tagged `i64`: a monomorphic scalar `Float` local. A value of
    /// such a local flows in registers; it is boxed only when it crosses into a
    /// uniform slot (a data field, a closure environment, an `apply_n` argument).
    /// Built from the recorded local types (and, for the entry, its unboxed-float
    /// parameters); see [`Translator::collect_f64_locals`].
    f64_locals: FxHashSet<usize>,
    /// Locals represented as an **untagged** `i64` (a raw machine integer, not a
    /// low-bit-tagged immediate or heap box): a monomorphic `Int` local whose
    /// *every* observation is `Int`. A raw int flows in registers/locals and
    /// carries no reference count (its `Dup`/`Drop` are no-ops); it is tagged (or
    /// boxed on >63-bit overflow) only where it crosses a uniform slot. The
    /// Cranelift variable is still `I64` — indistinguishable from a tagged word by
    /// type — so raw-ness of individual values is tracked separately in
    /// [`Self::raw_int_values`]. Built from the recorded local types (and, for the
    /// entry, reconciled to the parameter ABI); see [`Translator::collect_int_locals`].
    int_locals: FxHashSet<usize>,
    /// The Cranelift values currently known to hold a **raw, untagged `Int`** (the
    /// explicit analogue of the free [`Self::is_f64`] type test, which cannot
    /// distinguish a raw `i64` from a tagged one). Every site that produces a raw
    /// int records it here (see [`Self::mark_raw`]); boundary, merge, and inline
    /// arithmetic sites query [`Self::is_raw_int`].
    raw_int_values: FxHashSet<Value>,
    /// Tagged Bool results with a dominating raw predicate. Representation stays
    /// uniform at value boundaries; a direct branch can reuse the original test.
    bool_predicates: FxHashMap<Value, Value>,
    /// Single-use values may be forwarded only into an immediately following test.
    single_use_booleans: FxHashSet<LocalId>,
    pending_booleans: FxHashMap<LocalId, CExpr>,
    boolean_copy_budget: usize,
    /// SSA tag temporaries and the data local they inspect.
    tag_sources: FxHashMap<LocalId, LocalId>,
    tag_tests: FxHashMap<LocalId, (LocalId, u32)>,
    /// Facts valid only in the currently emitted branch.
    known_tags: FxHashMap<LocalId, u32>,
    /// Locals that hold a niche `Option` (wrapper-free): the base of a niche-
    /// annotated `DataTag`/`DataField`, which must stay niche for the identity
    /// projection to be correct. Built by [`Translator::collect_niche_locals`]. A
    /// niche value bound to any *other* local is converted to standard at the
    /// binding (uniform slots want the standard representation), so this set need
    /// only capture the match scrutinees.
    niche_locals: FxHashMap<usize, NicheKind>,
    /// Unannotated data inspections require the ordinary boxed representation.
    standard_data_locals: FxHashSet<usize>,
    /// The Cranelift values currently known to hold a niche `Option` (the analogue
    /// of [`Self::raw_int_values`]; a niche word is indistinguishable from a
    /// standard one by Cranelift type). Boundary sites query [`Self::niche_of`] to
    /// convert to the standard representation before a value crosses a uniform slot.
    niche_values: FxHashMap<Value, NicheKind>,
    /// Exact SSA results of constructing a niche None. Neither encoding
    /// owns a payload; both become the same immediate in a uniform slot.
    literal_none: FxHashSet<Value>,
    /// Numeric tag values derived from one immutable SSA word and its two tags.
    tag_bit_values: FxHashMap<Value, (Value, u32, u32)>,
    /// A raw power-of-two remainder and its immutable dividend/mask.
    remainder_masks: FxHashMap<Value, (Value, i64)>,
    /// Runtime-function import cache, keyed by symbol name. An owned `String` key
    /// (rather than `&'static str`) so an interned foreign symbol — a host
    /// capability or a user `foreign` function — caches alongside the fixed `fai_*`
    /// runtime symbols.
    runtime: FxHashMap<String, FuncRef>,
    literal_counter: usize,
    /// Per-shape data descriptors emitted for scalar-bearing cells, deduplicated
    /// by their scalar bitmap (one static per distinct bitmap used in this
    /// function). Each is a `{ kind = Data, scalar_bitmap, name = null }` static.
    descriptors: FxHashMap<u64, DataId>,
    /// Proven layouts of data cells constructed in this function, keyed by SSA
    /// value. Parameters and generic call results instead consult their descriptor.
    data_layouts: FxHashMap<Value, u64>,
    /// The field prefix of a value whose construction or structural type fixes it.
    data_offsets: FxHashMap<Value, usize>,
    /// Exact allocation sizes established by local fixed-shape resets.
    token_sizes: FxHashMap<Value, usize>,
    /// At most one bounded continuation is versioned per native function.
    float_layout_versioned: bool,
    /// Guarded scalar-only cells and their nonnull reset tokens. Duplicates and
    /// calls invalidate the uniqueness proof before a later reset can reuse it.
    unique_float_cells: FxHashSet<Value>,
    /// Read-only descendants of one resource-free root retained across this call.
    borrowed_cursors: FxHashSet<LocalId>,
    /// Consecutive projections whose owner is immediately dropped or reset.
    takeable_fields: FxHashSet<(LocalId, u32)>,
    /// Projections that borrow from the retained root.
    borrowed_projections: FxHashSet<(LocalId, u32)>,
    /// A guarded immortal entry for a loop-invariant callback parameter.
    invariant_callback: Option<(LocalId, usize, Value)>,
    /// A spread-result entry's local self-tail-call back-edge.
    spread_loop: Option<Block>,
    /// Prevents recursively cloning a versioned numeric-array loop.
    unique_array_versioned: bool,
    /// Array aliases proven to preserve the entry guard's unique ownership.
    unique_array_locals: FxHashSet<LocalId>,
    /// A bounded literal-append loop gets at most one guarded fast version.
    unique_string_versioned: bool,
    /// String aliases preserving a unique, nonempty inline buffer through appends.
    unique_string_locals: FxHashSet<LocalId>,
    /// Arrays whose existing borrowed ABI retains a caller owner for this call.
    /// A consuming alias must acquire a reference, so updates cannot change the
    /// borrowed array's length. This evidence never extends a value's lifetime.
    borrowed_array_params: FxHashSet<LocalId>,
    /// The enclosing tail-call loop, while translating a `Join` body: where
    /// `Recur` jumps back and where the loop's result exits.
    loop_ctx: Option<LoopCtx>,
    /// The destination-passing result slot's address (set by `HoleStart`, read by
    /// `HoleClose`), for a loop that builds a spine.
    result_slot: Option<Value>,
    /// The in-flight bounds-check-elimination facts at the current program point:
    /// difference constraints established by entry facts (seeded at the entry),
    /// `let`-bound arithmetic/lengths, and dominating guards. An `Array` access
    /// whose index it proves within `0..len` skips its inline bounds check.
    bounds: Bounds,
    /// The bounds facts as seeded at the function entry (the loop invariant), reset
    /// at a `Join` header so each loop body is analyzed from the entry facts.
    entry_bounds: Bounds,
    /// A callee's result facts (length/bounds of its result relative to its
    /// parameters), consulted when a `let` binds a saturated call so the result's
    /// length threads into the bounds graph.
    result_facts_of: &'a dyn Fn(DefId) -> ResultSig,
    /// When set, an elided bounds check is *retained* but routed to a distinct
    /// abort, so generative testing turns any unsound elision into a loud, located
    /// failure instead of a silent out-of-bounds read. Off in normal builds.
    bce_shadow: bool,
    /// Whether the program uses concurrency (see [`Bce::concurrent`]): when set,
    /// reference-count operations route to the branchful runtime `fai_dup`/
    /// `fai_drop` and array allocation to the runtime allocator, because a value may
    /// be shared across tasks and a task may migrate workers. Off for a
    /// single-threaded program, which keeps the fully inlined fast paths.
    concurrent: bool,
    /// The current thread's size-class free-list heads base (the result of one
    /// `fai_pool_heads` call), computed once in the entry block when this function
    /// inlines an Array allocation or a small-data construction in a tail loop.
    /// Other data allocations fetch it at their use site. The cached base is
    /// loop-invariant (execution is single-threaded), and
    /// the entry block dominates the whole body, so the inlined pool pop/push reuse
    /// this single value with no per-allocation call.
    pool_heads_base: Option<Value>,
    /// A generic (type-variable element) array's precomputed float self-tag
    /// (`array_is_float`), keyed by the array's pointer **value** — so a generic
    /// element access reuses one descriptor load per array value instead of
    /// reloading it on every element touch (the hot path of a generic in-place
    /// sort/traversal). Populated where the value is loop-invariant and dominates
    /// its uses: at the function entry for each generic array parameter, and at a
    /// `Join` (tail-loop) header for each loop-carried generic array parameter (its
    /// per-iteration block-parameter value). Keyed by value rather than by local so
    /// it hits through reference-counting aliases (a borrowed read of the parameter
    /// keeps the parameter's own value). Only populated when the body re-tags no
    /// buffer (it performs no `Array` allocation or `push`, the float-`push`
    /// self-stamp being the only writer of a descriptor word).
    array_float_tag: FxHashMap<Value, Value>,
    /// Whether this body re-tags no buffer (no `Array` allocation or `push`), so a
    /// generic array's self-tag is stable and may be cached in
    /// [`Self::array_float_tag`].
    array_tag_cacheable: bool,
}

/// The active tail-call loop being translated.
struct LoopCtx {
    fixed_point: Option<crate::fixed_point::Plan>,
    /// Auxiliary wrapping counters used by equality-only affine predicates.
    affine: Vec<(crate::affine_predicates::Predicate, Variable)>,
    /// The loop header (the `Recur` back-edge target).
    header: Block,
    /// The loop exit, taking the result as its block parameter.
    exit: Block,
    /// The loop-carried locals, reassigned (in order) by each `Recur`.
    params: Vec<LocalId>,
    /// Whether the loop result is a raw untagged `Int`, fixed by the first tail
    /// value that reaches the exit (see [`Translator::jump_to_exit`]); the exit
    /// block parameter is recorded raw accordingly.
    exit_raw: bool,
    /// The loop result's niche `Option` scheme, fixed by the first tail value that
    /// reaches the exit; later tail values are reconciled to it and the exit block
    /// parameter is recorded niche accordingly.
    exit_niche: Option<NicheKind>,
}

impl<M: Module> Translator<'_, M> {
    fn ptr(&self) -> types::Type {
        types::I64
    }

    fn var(&mut self, local: LocalId) -> Variable {
        let key = local.index();
        if let Some(v) = self.vars.get(&key) {
            return *v;
        }
        // A monomorphic scalar `Float` local is an unboxed `f64`; every other local
        // is a tagged 64-bit word.
        let ty = if self.f64_locals.contains(&key) { types::F64 } else { types::I64 };
        let var = self.builder.declare_var(ty);
        self.vars.insert(key, var);
        var
    }

    /// Whether `local` is represented as an unboxed `f64` (see [`Self::f64_locals`]).
    fn is_f64_local(&self, local: LocalId) -> bool {
        self.f64_locals.contains(&local.index())
    }

    /// Records which locals are unboxed `f64`s: a local is unboxed only when
    /// **every** observation of its type is a scalar `Float`. A local seen with
    /// both `Float` and another (or unknown) type — e.g. a contract binder
    /// destructured from a packed tuple via a synthesized, untyped projection but
    /// used as a `Float` in the body — stays boxed, so its variable type and the
    /// value bound into it agree. (The entry's unboxed-`Float` parameters are added
    /// by the raw calling convention; see where the parameter ABI is consulted.)
    fn collect_f64_locals(&mut self, body: &CExpr) {
        let mut float_seen = FxHashSet::default();
        let mut other_seen = FxHashSet::default();
        collect_float_observations(body, &mut float_seen, &mut other_seen);
        self.f64_locals = float_seen.difference(&other_seen).copied().collect();
    }

    /// Whether `local` is represented as an untagged raw `i64` (see
    /// [`Self::int_locals`]).
    fn is_int_local(&self, local: LocalId) -> bool {
        self.int_locals.contains(&local.index())
    }

    /// Records which locals are untagged raw `i64`s: a local is raw only when
    /// **every** observation of its type is `Int` (the same conservative rule as
    /// [`Self::collect_f64_locals`]). A local seen with both `Int` and another (or
    /// unknown) type stays tagged, so its variable and the values bound into it
    /// agree. Parameters are reconciled afterwards to the entry's `Int` ABI (see
    /// where the parameter ABI is consulted): an `int_param` is forced raw, and a
    /// tagged-`Int` parameter — i.e. offset evidence — is forced out.
    fn collect_int_locals(&mut self, body: &CExpr) {
        let mut int_seen = FxHashSet::default();
        let mut other_seen = FxHashSet::default();
        collect_int_observations(body, &mut int_seen, &mut other_seen);
        self.int_locals = int_seen.difference(&other_seen).copied().collect();
    }

    /// Whether the Cranelift value `v` is an unboxed `f64`.
    fn is_f64(&self, v: Value) -> bool {
        self.builder.func.dfg.value_type(v) == types::F64
    }

    /// Whether the Cranelift value `v` holds a raw, untagged `Int` (recorded in
    /// [`Self::raw_int_values`]). The explicit analogue of [`Self::is_f64`], needed
    /// because a raw `i64` and a tagged immediate share the Cranelift `I64` type.
    fn is_raw_int(&self, v: Value) -> bool {
        self.raw_int_values.contains(&v)
    }

    /// Records `v` as a raw, untagged `Int` and returns it (for chaining at a
    /// raw-producing site).
    fn mark_raw(&mut self, v: Value) -> Value {
        self.raw_int_values.insert(v);
        v
    }

    /// Records an SSA value whose semantic type is already a niche Option.
    /// Payload-to-Option construction must first give the value a fresh identity
    /// so this metadata does not change the interpretation of live payload aliases.
    fn mark_niche(&mut self, v: Value, k: NicheKind) -> Value {
        self.niche_values.insert(v, k);
        v
    }

    /// The niche scheme `v` holds, if it is a niche `Option` value.
    fn niche_of(&self, v: Value) -> Option<NicheKind> {
        self.niche_values.get(&v).copied()
    }

    /// The niche scheme of `local`, if it is classified niche (see
    /// [`Self::niche_locals`]).
    fn niche_local(&self, local: LocalId) -> Option<NicheKind> {
        self.niche_locals.get(&local.index()).copied()
    }

    /// Records which locals hold a niche `Option`, so [`Self::use_var`] re-marks
    /// their values niche and [`Self::define_var`] keeps them niche rather than
    /// converting to standard. Sources, combined and then propagated to a fixpoint:
    ///
    /// * **use-based** (mandatory) — the base of every niche-annotated
    ///   `DataTag`/`DataField` (a match scrutinee): the annotation drives the tag
    ///   test / identity projection, so the base *must* be niche.
    /// * **parameter seeds** — a parameter the entry ABI passes in the niche
    ///   encoding, so a forwarded niche parameter is not reverted at entry.
    /// * **def-based propagation** — a local bound to (aliasing, branching to, or
    ///   recurring with) a niche-producing value is itself niche; iterated to a
    ///   fixpoint so an alias chain or a loop back-edge converges.
    ///
    /// Classification is **liberal**: keeping a niche value wrapper-free across
    /// every local, branch merge, and loop carry avoids the niche→standard→niche
    /// round trip (whose niche→standard half heap-allocates a `Some` cell). Both
    /// schemes are propagated. Locals inspected without a niche annotation must
    /// remain standard, including a generic result instantiated at `Option Float`
    /// or a nested Option. Other sources are reconciled at their binding.
    fn collect_niche_locals(&mut self, body: &CExpr, param_niche: &[(usize, NicheKind)]) {
        let mut uses: FxHashMap<usize, Option<NicheKind>> = FxHashMap::default();
        // Mandatory: the base of every niche-annotated tag test / projection.
        self.collect_niche_uses(body, &mut uses);
        self.standard_data_locals =
            uses.iter().filter_map(|(local, kind)| kind.is_none().then_some(*local)).collect();
        let mut map: FxHashMap<usize, NicheKind> =
            uses.into_iter().filter_map(|(local, kind)| kind.map(|kind| (local, kind))).collect();
        // Seed parameters the entry ABI passes already in the niche encoding, so a
        // niche parameter forwarded or merged in the body is not reverted to the
        // standard representation at the entry.
        for &(p, k) in param_niche {
            if !self.standard_data_locals.contains(&p) {
                map.entry(p).or_insert(k);
            }
        }
        // Propagate niche-ness to a fixpoint: a local bound to (aliasing,
        // branching to, or recurring with) a niche value is itself niche. Monotone
        // (classifications are only added), so it converges. Unannotated data
        // inspections remain standard; `define_var`/the entry reconcile other
        // source to the niche encoding (a non-allocating `ensure_niche`). This keeps
        // a niche `Option` wrapper-free across control-flow merges and loop carries
        // instead of round-tripping through the standard (heap-allocated) form.
        loop {
            let mut changed = false;
            self.collect_niche_defs(body, None, &mut map, &mut changed);
            if !changed {
                break;
            }
        }
        self.niche_locals = map;
    }

    /// The use-based pass: a `Local` base of a niche `DataTag`/`DataField`.
    fn collect_niche_uses(&self, e: &CExpr, out: &mut FxHashMap<usize, Option<NicheKind>>) {
        let note = |base: &CExpr,
                    niche: Option<NicheKind>,
                    out: &mut FxHashMap<usize, Option<NicheKind>>| {
            if let ExprKind::Local(l) = &base.kind {
                if niche.is_some() {
                    out.insert(l.index(), niche);
                } else {
                    out.entry(l.index()).or_insert(None);
                }
            }
        };
        match &e.kind {
            ExprKind::DataTag { base, niche } => {
                note(base, *niche, out);
                self.collect_niche_uses(base, out);
            }
            ExprKind::DataField { base, niche, .. } => {
                note(base, *niche, out);
                self.collect_niche_uses(base, out);
            }
            ExprKind::Lit(_)
            | ExprKind::Local(_)
            | ExprKind::Global(_)
            | ExprKind::MakeClosure { .. }
            | ExprKind::Error => {}
            ExprKind::Prim { args, .. }
            | ExprKind::Foreign { args, .. }
            | ExprKind::MakeData { args, .. }
            | ExprKind::Recur { args }
            | ExprKind::Spread { components: args } => {
                args.iter().for_each(|a| self.collect_niche_uses(a, out));
            }
            ExprKind::App { func, args, .. } => {
                self.collect_niche_uses(func, out);
                args.iter().for_each(|a| self.collect_niche_uses(a, out));
            }
            ExprKind::If { cond, then, els } => {
                self.collect_niche_uses(cond, out);
                self.collect_niche_uses(then, out);
                self.collect_niche_uses(els, out);
            }
            ExprKind::Let { value, body, .. }
            | ExprKind::Reset { value, body, .. }
            | ExprKind::LetMany { value, body, .. } => {
                self.collect_niche_uses(value, out);
                self.collect_niche_uses(body, out);
            }
            ExprKind::FreeReuse { body, .. }
            | ExprKind::Dup { body, .. }
            | ExprKind::Drop { body, .. }
            | ExprKind::Join { body, .. }
            | ExprKind::HoleStart { body, .. } => self.collect_niche_uses(body, out),
            ExprKind::HoleFill { cell, .. } => self.collect_niche_uses(cell, out),
            ExprKind::HoleClose { base, .. } => self.collect_niche_uses(base, out),
        }
    }

    /// One monotone propagation pass for the def-based classification: a local
    /// bound to (or a loop parameter fed by) a niche-producing value is itself
    /// niche. `join` is the enclosing loop's parameters, so a `Recur` argument
    /// classifies the matching loop-carried parameter. Sets `changed` when it adds
    /// a classification, so [`Self::collect_niche_locals`] can iterate to a fixpoint
    /// (an alias chain or a loop back-edge may need more than one pass).
    fn collect_niche_defs(
        &self,
        e: &CExpr,
        join: Option<&[LocalId]>,
        out: &mut FxHashMap<usize, NicheKind>,
        changed: &mut bool,
    ) {
        let note = |out: &mut FxHashMap<usize, NicheKind>, local: usize, k, changed: &mut bool| {
            if self.standard_data_locals.contains(&local) {
                return;
            }
            if let std::collections::hash_map::Entry::Vacant(slot) = out.entry(local) {
                slot.insert(k);
                *changed = true;
            }
        };
        match &e.kind {
            ExprKind::Let { local, value, body } => {
                if let Some(k) = self.expr_niche_kind(value, out) {
                    note(out, local.index(), k, changed);
                }
                self.collect_niche_defs(value, join, out, changed);
                self.collect_niche_defs(body, join, out, changed);
            }
            ExprKind::If { cond, then, els } => {
                self.collect_niche_defs(cond, join, out, changed);
                self.collect_niche_defs(then, join, out, changed);
                self.collect_niche_defs(els, join, out, changed);
            }
            ExprKind::Recur { args } => {
                // A `Recur` argument flows into the matching loop-carried parameter,
                // so a niche argument makes that parameter niche.
                if let Some(params) = join {
                    for (p, a) in params.iter().zip(args) {
                        if let Some(k) = self.expr_niche_kind(a, out) {
                            note(out, p.index(), k, changed);
                        }
                    }
                }
                args.iter().for_each(|a| self.collect_niche_defs(a, join, out, changed));
            }
            ExprKind::Prim { args, .. }
            | ExprKind::Foreign { args, .. }
            | ExprKind::MakeData { args, .. }
            | ExprKind::Spread { components: args } => {
                args.iter().for_each(|a| self.collect_niche_defs(a, join, out, changed));
            }
            ExprKind::App { func, args, .. } => {
                self.collect_niche_defs(func, join, out, changed);
                args.iter().for_each(|a| self.collect_niche_defs(a, join, out, changed));
            }
            ExprKind::DataTag { base, .. } => self.collect_niche_defs(base, join, out, changed),
            ExprKind::DataField { base, .. } => self.collect_niche_defs(base, join, out, changed),
            // A letmany binds scalar-float result components (never a niche Option).
            ExprKind::Reset { value, body, .. } | ExprKind::LetMany { value, body, .. } => {
                self.collect_niche_defs(value, join, out, changed);
                self.collect_niche_defs(body, join, out, changed);
            }
            // A `Join` introduces a fresh loop scope: its body's `Recur`s feed
            // `params`, so recurse with this join's parameters as the context.
            ExprKind::Join { params, body } => {
                self.collect_niche_defs(body, Some(params), out, changed);
            }
            ExprKind::FreeReuse { body, .. }
            | ExprKind::Dup { body, .. }
            | ExprKind::Drop { body, .. }
            | ExprKind::HoleStart { body, .. } => {
                self.collect_niche_defs(body, join, out, changed);
            }
            ExprKind::HoleFill { cell, .. } => self.collect_niche_defs(cell, join, out, changed),
            ExprKind::HoleClose { base, .. } => self.collect_niche_defs(base, join, out, changed),
            ExprKind::Lit(_)
            | ExprKind::Local(_)
            | ExprKind::Global(_)
            | ExprKind::MakeClosure { .. }
            | ExprKind::Error => {}
        }
    }

    /// The niche scheme a sub-expression's result holds, if any: a niche
    /// construction, a niche-returning saturated direct call, an alias of a niche
    /// local, or the result of an `if`/`let` whose value is niche.
    fn expr_niche_kind(&self, e: &CExpr, map: &FxHashMap<usize, NicheKind>) -> Option<NicheKind> {
        match &e.kind {
            ExprKind::MakeData { niche, .. } => *niche,
            ExprKind::Local(l) => map.get(&l.index()).copied(),
            ExprKind::App { func, args, .. } => {
                if let ExprKind::Global(def) = func.kind {
                    let arity = (self.arity_of)(def);
                    if arity > 0 && args.len() == arity {
                        return (self.signature_of)(def).niche_return();
                    }
                }
                None
            }
            ExprKind::If { then, els, .. } => {
                self.expr_niche_kind(then, map).or_else(|| self.expr_niche_kind(els, map))
            }
            ExprKind::Let { body, .. } => self.expr_niche_kind(body, map),
            // A reference-count or reuse wrapper leaves the wrapped value's
            // representation unchanged: the expression's result is the body's value,
            // so see through to it (reference counting wraps branch results in
            // `drop`/`dup`, which must not hide a niche `Option` from classification).
            ExprKind::Dup { body, .. }
            | ExprKind::Drop { body, .. }
            | ExprKind::Reset { body, .. }
            | ExprKind::FreeReuse { body, .. } => self.expr_niche_kind(body, map),
            _ => None,
        }
    }

    /// Converts an owned niche `Option` value to the standard boxed representation
    /// (and forgets its niche-ness). A niche value crossing into a uniform slot
    /// (a data field, closure environment, `apply_n` argument, uniform return)
    /// passes through here.
    fn niche_to_std(&mut self, v: Value, k: NicheKind) -> Value {
        if self.literal_none.contains(&v) {
            return self.builder.ins().iconst(types::I64, 1);
        }
        match k {
            NicheKind::A => self.call1("fai_niche_a_to_std", v),
            NicheKind::B => self.call1("fai_niche_b_to_std", v),
        }
    }

    /// Converts an owned standard `Option` value to the niche representation of
    /// scheme `k`, recording it niche. A value read from a uniform slot into a
    /// niche local passes through here.
    fn std_to_niche(&mut self, v: Value, k: NicheKind) -> Value {
        let sym = match k {
            NicheKind::A => "fai_std_to_niche_a",
            NicheKind::B => "fai_std_to_niche_b",
        };
        let r = self.call1(sym, v);
        self.mark_niche(r, k)
    }

    /// Coerces `v` to niche scheme `k`. Switching schemes changes only the None
    /// sentinel; their owned Some payloads share the same uniform representation.
    fn ensure_niche(&mut self, v: Value, k: NicheKind) -> Value {
        match self.niche_of(v) {
            Some(current) if current == k => v,
            Some(current) => {
                let immediate = self.builder.ins().iconst(types::I64, 1);
                let sentinel = self.runtime_data_addr("FAI_NONE_VALUE");
                let (old_none, new_none) = match current {
                    NicheKind::A => (immediate, sentinel),
                    NicheKind::B => (sentinel, immediate),
                };
                let is_none = self.builder.ins().icmp(IntCC::Equal, v, old_none);
                let result = self.builder.ins().select(is_none, new_none, v);
                self.mark_niche(result, k)
            }
            None => self.std_to_niche(v, k),
        }
    }

    /// Coerces an owned value to a raw, untagged `Int`: a value already known raw
    /// passes through; any other (a tagged immediate or a boxed `Int`) is untagged
    /// or unboxed-and-released ([`Self::unbox_int_to_raw`]) and recorded raw. For an
    /// **owned** int value (a `let`/argument/return result, or a consumed
    /// `apply_n`/forced-global result).
    fn as_raw_int(&mut self, v: Value) -> Value {
        if self.is_raw_int(v) {
            v
        } else {
            let raw = self.unbox_int_to_raw(v);
            self.mark_raw(raw)
        }
    }

    /// Reads an `Int` field/slot word as a raw `i64` **without** releasing it (a
    /// borrow — the owning cell is dropped later): an immediate (low bit set) is
    /// untagged; a boxed (large) `Int` is read from its value field. Mirrors
    /// [`Self::borrowing_unbox`] for floats. Keep the full-width fallback out of
    /// the common immediate scan's instruction path.
    fn borrow_unbox_int_to_raw(&mut self, v: Value) -> Value {
        let imm_b = self.builder.create_block();
        let box_b = self.builder.create_block();
        self.builder.set_cold_block(box_b);
        let merge_b = self.builder.create_block();
        self.builder.append_block_param(merge_b, types::I64);
        let bit = self.builder.ins().band_imm(v, 1);
        self.builder.ins().brif(bit, imm_b, &[], box_b, &[]);

        self.builder.switch_to_block(imm_b);
        self.builder.seal_block(imm_b);
        let imm = self.builder.ins().sshr_imm(v, 1);
        self.builder.ins().jump(merge_b, &[imm.into()]);

        self.builder.switch_to_block(box_b);
        self.builder.seal_block(box_b);
        let off = i32::try_from(rt::INT_VALUE_OFFSET).expect("int value offset");
        let val = self.builder.ins().load(types::I64, MemFlags::trusted(), v, off);
        self.builder.ins().jump(merge_b, &[val.into()]);

        self.builder.switch_to_block(merge_b);
        self.builder.seal_block(merge_b);
        self.builder.block_params(merge_b)[0]
    }

    /// Reinterprets an `f64`'s bits as an `i64` (no conversion).
    fn f64_to_i64(&mut self, f: Value) -> Value {
        self.builder.ins().bitcast(types::I64, MemFlags::new(), f)
    }

    /// Reinterprets an `i64`'s bits as an `f64` (no conversion).
    fn i64_to_f64(&mut self, bits: Value) -> Value {
        self.builder.ins().bitcast(types::F64, MemFlags::new(), bits)
    }

    /// Boxes an unboxed `f64` as a heap `Float` value (a tagged pointer).
    fn box_float(&mut self, f: Value) -> Value {
        let bits = self.f64_to_i64(f);
        self.call1("fai_box_float", bits)
    }

    /// Reads a boxed `Float`'s `f64` value **without** releasing the box (the
    /// caller does not own it — its owner drops it later).
    fn borrowing_unbox(&mut self, boxed: Value) -> Value {
        let off = i32::try_from(rt::FLOAT_VALUE_OFFSET).expect("float value offset");
        let bits = self.builder.ins().load(types::I64, MemFlags::trusted(), boxed, off);
        self.i64_to_f64(bits)
    }

    /// Reads a boxed `Float`'s `f64` value and **releases** the box (the caller
    /// owns it: an `apply_n`/generic-call result, a forced `Float` global, or an
    /// owned boxed parameter), so the unboxed value carries no reference count.
    fn owning_unbox(&mut self, boxed: Value) -> Value {
        let f = self.borrowing_unbox(boxed);
        self.call_drop(boxed);
        f
    }

    /// Coerces a value into the uniform boxed/immediate representation: an unboxed
    /// `f64` is boxed; a raw untagged `Int` is tagged (or boxed on >63-bit
    /// overflow); anything else is already a tagged word.
    fn ensure_boxed(&mut self, v: Value) -> Value {
        if self.is_f64(v) {
            self.box_float(v)
        } else if self.is_raw_int(v) {
            self.box_or_tag_int(v)
        } else if let Some(k) = self.niche_of(v) {
            // A niche `Option` crossing into a uniform slot becomes a standard cell.
            self.niche_to_std(v, k)
        } else {
            v
        }
    }

    /// Evaluates `e` and coerces the result into the uniform representation, for a
    /// value flowing into a boxed slot (a data field, environment, or argument).
    fn expr_boxed(&mut self, e: &CExpr) -> Value {
        let v = self.expr(e);
        if self.concurrent
            && self.is_raw_int(v)
            && let Some(word) = self.literal_int_slot(v)
        {
            return word;
        }
        if self.is_raw_int(v) && self.bounds.integer_in_range(e, i64::MIN / 2, i64::MAX / 2) {
            let tagged = self.tag_int(v);
            if self.bce_shadow {
                let recovered = self.builder.ins().sshr_imm(tagged, 1);
                let fits = self.builder.ins().icmp(IntCC::Equal, recovered, v);
                let valid = self.builder.create_block();
                let invalid = self.builder.create_block();
                self.builder.ins().brif(fits, valid, &[], invalid, &[]);
                self.builder.switch_to_block(invalid);
                self.builder.seal_block(invalid);
                self.runtime_fault("fai_bce_unsound_panic", &[], false);
                self.builder.switch_to_block(valid);
                self.builder.seal_block(valid);
            }
            tagged
        } else {
            self.ensure_boxed(v)
        }
    }

    /// Coerces a function body's result for the uniform (boxed) ABI: an unboxed
    /// `f64` result is boxed. (The raw-bits return ABI overrides this where it
    /// applies; see where the return ABI is consulted.)
    fn boxed_return(&mut self, v: Value) -> Value {
        self.ensure_boxed(v)
    }

    /// Coerces a function body's result to an unboxed `f64`, for the register float
    /// return ABI: an unboxed `f64` passes through; a boxed `Float` (the uniform
    /// fallback, e.g. a mutual-recursion member wrapper's combined-call result) is
    /// unboxed first, releasing the box.
    fn f64_return(&mut self, v: Value) -> Value {
        if self.is_f64(v) { v } else { self.owning_unbox(v) }
    }

    /// Coerces a function body's result for the raw-bits float return ABI (a
    /// uniform entry: row-polymorphic or nullary): the unboxed `f64`
    /// ([`Self::f64_return`]) bit-reinterpreted to `i64`.
    fn raw_float_return(&mut self, v: Value) -> Value {
        let f = self.f64_return(v);
        self.f64_to_i64(f)
    }

    /// Binds `local` to `value`, the single coercion point reconciling an owned
    /// value's representation with the local's classification. A raw-`Int` local
    /// takes the value untagged ([`Self::as_raw_int`]); a uniform local takes a raw
    /// int tagged/boxed. A float crossing a generic local is boxed, and an `f64`
    /// local consumes any incoming box. A no-op in the common cases (raw→raw in a
    /// normal function, tagged→tagged in a combined function); only a
    /// conflicting-observation local actually converts.
    fn define_var(&mut self, local: LocalId, value: Value) {
        let var = self.var(local);
        let value = if let Some(k) = self.niche_local(local) {
            // A niche scrutinee local holds the niche representation; convert a
            // standard incoming value (e.g. from a generic source or a uniform
            // entry parameter).
            self.ensure_niche(value, k)
        } else if self.niche_of(value).is_some() {
            // A niche value bound to a non-niche local crosses into a uniform slot.
            self.ensure_boxed(value)
        } else if self.is_int_local(local) {
            self.as_raw_int(value)
        } else if self.is_f64_local(local) {
            self.f64_return(value)
        } else {
            self.ensure_boxed(value)
        };
        self.builder.def_var(var, value);
    }

    /// A uniform Result slot can be interpreted as different data types in
    /// different arms. Give an alias of the slot its own SSA identity before
    /// it can acquire a header offset or scalar bitmap. Ordinary reads keep
    /// their identity, including relocations to permanent closures used as
    /// fields of a dictionary.
    fn bind_let(&mut self, local: LocalId, value: &CExpr) {
        let mut v = self.expr(value);
        if value.ty == Ty::Error
            && matches!(fai_core::bounds::peel_rc(value).kind, ExprKind::Local(_))
            && !self.is_f64(v)
            && !self.is_raw_int(v)
            && self.niche_of(v).is_none()
        {
            v = self.builder.ins().iadd_imm(v, 0);
        }
        self.define_var(local, v);
        self.bce_transfer(local, value);
    }

    fn use_var(&mut self, local: LocalId) -> Value {
        let var = self.var(local);
        let v = self.builder.use_var(var);
        // A raw-`Int` local's value is untagged; record it so consumers treat it
        // raw (the variable's `I64` type cannot convey this).
        if self.is_int_local(local) {
            self.mark_raw(v);
        }
        // A niche-`Option` local's value is the wrapper-free encoding; record it so
        // boundary sites convert it back to standard before a uniform slot.
        if let Some(k) = self.niche_local(local) {
            self.mark_niche(v, k);
        } else if let Some(shape) = self.local_data_shape(local) {
            if rt::compact_data_metadata(shape.max_tag, shape.max_fields as usize, shape.scalars)
                .is_some()
            {
                self.data_offsets.insert(v, rt::COMPACT_FIELDS_OFFSET);
            }
            if shape.scalars == 0 {
                self.data_layouts.insert(v, 0);
            }
        }
        v
    }

    fn local_data_shape(&self, local: LocalId) -> Option<DataShape> {
        let shapes = self.lowered.data_shapes.get(self.fn_index)?;
        let index = shapes.binary_search_by_key(&local.index(), |(id, _)| id.index()).ok()?;
        Some(shapes[index].1)
    }

    /// `local`'s known static type, if recorded (see the `var_tys` pre-pass).
    fn var_ty(&self, local: LocalId) -> Option<&Ty> {
        self.var_tys.get(&local.index())
    }

    /// How to inline a `Dup` of `local`: raw scalar locals carry no reference
    /// counts, including ABI parameters in otherwise untyped wrappers. A tag
    /// check on a raw bit pattern could mistake it for a pointer. Otherwise use its
    /// static type ([`dup_class`]), or a tag-checked increment when the type is
    /// unknown (the safe default).
    fn dup_plan(&self, local: LocalId) -> DupPlan {
        if self.is_int_local(local) || self.is_f64_local(local) {
            return DupPlan::NoOp;
        }
        match self.var_ty(local) {
            Some(ty) => dup_class(ty),
            None => DupPlan::Incr { tag_check: true },
        }
    }

    /// How to inline a `Drop` of `local`: a no-op for a raw scalar local
    /// (see [`Self::dup_plan`]); otherwise from its static type ([`drop_class`]), or
    /// a tag-checked runtime drop when the type is unknown (the polymorphic fallback).
    fn drop_plan(&self, local: LocalId) -> DropPlan {
        if self.is_int_local(local) || self.is_f64_local(local) {
            return DropPlan::NoOp;
        }
        match self.var_ty(local) {
            Some(ty) => drop_class(ty),
            None => DropPlan::Runtime,
        }
    }

    /// Loads `base[index]` (a tagged word).
    fn load_slot(&mut self, base: Value, index: usize) -> Value {
        let offset = i32::try_from(index * 8).expect("slot offset");
        self.builder.ins().load(types::I64, MemFlags::trusted(), base, offset)
    }

    /// A reference to a runtime function (cached per translation), keyed by symbol
    /// name. Accepts any `&str` — a fixed `fai_*` literal or an interned foreign
    /// symbol — caching by owned key on first use.
    fn runtime(&mut self, name: &str, params: usize, returns: bool) -> FuncRef {
        self.unique_float_cells.clear();
        if let Some(r) = self.runtime.get(name) {
            return *r;
        }
        let mut sig = self.module.make_signature();
        for _ in 0..params {
            sig.params.push(AbiParam::new(types::I64));
        }
        if returns {
            sig.returns.push(AbiParam::new(types::I64));
        }
        let id =
            self.module.declare_function(name, Linkage::Import, &sig).expect("declare runtime");
        let r = self.module.declare_func_in_func(id, self.builder.func);
        self.runtime.insert(name.to_owned(), r);
        r
    }

    fn call1(&mut self, name: &'static str, a: Value) -> Value {
        if name == "fai_dup" && self.immortal_values.contains_key(&a) {
            return a;
        }
        let f = self.runtime(name, 1, true);
        let call = self.builder.ins().call(f, &[a]);
        self.builder.inst_results(call)[0]
    }

    fn call_drop(&mut self, value: Value) {
        if self.immortal_values.contains_key(&value) {
            return;
        }
        let f = self.runtime("fai_drop", 1, false);
        self.builder.ins().call(f, &[value]);
    }

    fn call_dup(&mut self, value: Value) {
        self.call1("fai_dup", value);
    }

    /// Skip runtime calls for uniform words without a mutable count. Test the
    /// tag before inspecting any header. The immortal bit is disjoint from
    /// shared counts and compact metadata; only the runtime changes a count.
    fn counted_call(
        &mut self,
        value: Value,
        tag_check: bool,
        immortal_check: bool,
        call: fn(&mut Self, Value),
    ) {
        if self.immortal_values.contains_key(&value) {
            return;
        }
        if !tag_check && !immortal_check {
            return call(self, value);
        }
        let cont = self.builder.create_block();
        if tag_check {
            let boxed = self.builder.create_block();
            let bit = self.builder.ins().band_imm(value, 1);
            self.builder.ins().brif(bit, cont, &[], boxed, &[]);
            self.builder.switch_to_block(boxed);
            self.builder.seal_block(boxed);
        }
        if immortal_check {
            let counted = self.builder.create_block();
            let header = self.builder.ins().atomic_load(types::I64, MemFlags::trusted(), value);
            let immortal = self.builder.ins().band_imm(header, rt::IMMORTAL_RC as i64);
            self.builder.ins().brif(immortal, cont, &[], counted, &[]);
            self.builder.switch_to_block(counted);
            self.builder.seal_block(counted);
        }
        call(self, value);
        self.builder.ins().jump(cont, &[]);
        self.builder.switch_to_block(cont);
        self.builder.seal_block(cont);
    }

    /// Both operations skip the same scalar locals. A niche Option may be
    /// an immediate, an immortal sentinel, or the payload itself.
    fn concurrent_local_rc(&mut self, local: LocalId, call: fn(&mut Self, Value)) {
        if let DupPlan::Incr { tag_check } = self.dup_plan(local) {
            let value = self.use_var(local);
            let niche = self.niche_local(local).is_some();
            if !niche && self.local_data_shape(local).is_some_and(|shape| shape.always_boxed) {
                return call(self, value);
            }
            let immortal = niche || self.var_ty(local).is_none_or(may_be_immortal);
            self.counted_call(value, tag_check || niche, immortal, call);
        }
    }

    /// Calls a runtime fault known not to return, retaining its diagnostic before
    /// terminating the CFG. `returns` matches the import's ordinary ABI (integer
    /// division has a result on other paths), not this call site's behavior.
    fn runtime_fault(&mut self, name: &str, args: &[Value], returns: bool) {
        let function = self.runtime(name, args.len(), returns);
        self.builder.ins().call(function, args);
        self.builder.ins().trap(TrapCode::unwrap_user(1));
    }

    /// Continues expression construction after a terminal instruction, in a
    /// predecessor-free block. This placeholder has no executable incoming edge.
    fn unreachable_value(&mut self) -> Value {
        let dead = self.builder.create_block();
        self.builder.switch_to_block(dead);
        self.builder.seal_block(dead);
        self.builder.ins().iconst(types::I64, rt::FAI_UNIT)
    }

    /// Duplicates `local` (increments its reference count) inline, per its
    /// [`DupPlan`]: an immediate is a no-op, an always-boxed value increments
    /// unconditionally, and any other value guards the increment with a tag-check.
    fn dup_local(&mut self, local: LocalId) {
        if let Some((callback, _, code)) = self.invariant_callback
            && callback == local
        {
            let counted = self.builder.create_block();
            let done = self.builder.create_block();
            self.builder.ins().brif(code, done, &[], counted, &[]);
            self.builder.switch_to_block(counted);
            self.builder.seal_block(counted);
            self.dup_local_counted(local);
            self.builder.ins().jump(done, &[]);
            self.builder.switch_to_block(done);
            self.builder.seal_block(done);
        } else {
            self.dup_local_counted(local);
        }
    }

    fn dup_local_counted(&mut self, local: LocalId) {
        if self.borrowed_cursors.contains(&local) {
            return;
        }
        if self.concurrent {
            self.concurrent_local_rc(local, Self::call_dup);
            return;
        }
        // A niche Scheme-B `Option`'s `None` is the immortal sentinel, which carries
        // no reference count, so its dup must skip it (a `Some` immediate likewise);
        // only a boxed `Some` payload is incremented.
        if self.niche_local(local) == Some(NicheKind::B) {
            self.dup_niche_b(local);
            return;
        }
        match self.dup_plan(local) {
            DupPlan::NoOp => {}
            DupPlan::Incr { tag_check } => self.emit_rc_incr(local, tag_check),
        }
    }

    /// Releases `local` at its last use, per its [`DropPlan`]: a no-op for an
    /// immediate, an unrolled release for a fixed-shape cell, a direct free for a
    /// boxed leaf, a runtime child-release for other data, and the runtime drop as
    /// the tag-checked fallback for an unknown type.
    fn drop_local(&mut self, local: LocalId) {
        if self.borrowed_cursors.contains(&local) {
            return;
        }
        if self.concurrent {
            self.concurrent_local_rc(local, Self::call_drop);
            return;
        }
        // A niche Scheme-B `Option`'s `None` is the immortal sentinel, which carries
        // no reference count, so its drop must skip it (a `Some` immediate likewise);
        // only a boxed `Some` payload is released.
        if self.niche_local(local) == Some(NicheKind::B) {
            self.drop_niche_b(local);
            return;
        }
        match self.drop_plan(local) {
            DropPlan::NoOp => {}
            DropPlan::Fixed(fields) => self.emit_inline_drop(local, &fields),
            DropPlan::Leaf { tag_check } => {
                self.emit_rc_dec_then(local, tag_check, |s, cell| {
                    // A proven leaf has no reference-counted children,
                    // so a dead one is reclaimed directly.
                    let free = s.runtime("fai_free", 1, false);
                    s.builder.ins().call(free, &[cell]);
                });
            }
            DropPlan::Data { tag_check } => {
                self.emit_rc_dec_then(local, tag_check, |s, cell| {
                    // A variable-shape cell's children are recovered from its
                    // descriptor and released by the runtime (iteratively, so a
                    // deep structure never overflows the native stack).
                    let f = s.runtime("fai_drop_dead", 1, false);
                    s.builder.ins().call(f, &[cell]);
                });
            }
            DropPlan::Runtime => {
                let v = self.use_var(local);
                self.counted_call(v, true, false, Self::call_drop);
            }
        }
    }

    /// Dups a niche Scheme-B `Option` local: skip an immediate (a `Some` whose
    /// payload is itself immediate) and the immortal `None` sentinel — neither
    /// carries a reference count — and increment only a boxed `Some` payload.
    fn dup_niche_b(&mut self, local: LocalId) {
        let cell = self.use_var(local);
        let sentinel = self.runtime_data_addr("FAI_NONE_VALUE");
        let sentinel_b = self.builder.create_block();
        let incr_b = self.builder.create_block();
        let cont_b = self.builder.create_block();
        // An immediate (low bit set) carries no count.
        let bit = self.builder.ins().band_imm(cell, 1);
        self.builder.ins().brif(bit, cont_b, &[], sentinel_b, &[]);

        // A boxed value: the immortal sentinel is skipped, any other (a boxed `Some`
        // payload) is incremented.
        self.builder.switch_to_block(sentinel_b);
        self.builder.seal_block(sentinel_b);
        let is_sentinel = self.builder.ins().icmp(IntCC::Equal, cell, sentinel);
        self.builder.ins().brif(is_sentinel, cont_b, &[], incr_b, &[]);

        self.builder.switch_to_block(incr_b);
        self.builder.seal_block(incr_b);
        self.increment_boxed_rc(cell);
        self.builder.ins().jump(cont_b, &[]);

        self.builder.switch_to_block(cont_b);
        self.builder.seal_block(cont_b);
    }

    /// Drops a niche Scheme-B `Option` local: skip an immediate and the immortal
    /// `None` sentinel, and release only a boxed `Some` payload (its children
    /// recovered by kind at zero).
    fn drop_niche_b(&mut self, local: LocalId) {
        let cell = self.use_var(local);
        let sentinel = self.runtime_data_addr("FAI_NONE_VALUE");
        let sentinel_b = self.builder.create_block();
        let dec_b = self.builder.create_block();
        let cont_b = self.builder.create_block();
        // An immediate (low bit set) carries no count.
        let bit = self.builder.ins().band_imm(cell, 1);
        self.builder.ins().brif(bit, cont_b, &[], sentinel_b, &[]);

        // A boxed value: the immortal sentinel is skipped.
        self.builder.switch_to_block(sentinel_b);
        self.builder.seal_block(sentinel_b);
        let is_sentinel = self.builder.ins().icmp(IntCC::Equal, cell, sentinel);
        self.builder.ins().brif(is_sentinel, cont_b, &[], dec_b, &[]);

        // A boxed `Some` payload: decrement, and release its children at zero.
        self.builder.switch_to_block(dec_b);
        self.builder.seal_block(dec_b);
        self.emit_rc_dec_then_value(cell, false, true, |s, value| {
            let f = s.runtime("fai_drop_dead", 1, false);
            s.builder.ins().call(f, &[value]);
        });
        self.builder.ins().jump(cont_b, &[]);

        self.builder.switch_to_block(cont_b);
        self.builder.seal_block(cont_b);
    }

    /// Emits an in-place reference-count increment of `local`. When `tag_check`,
    /// an immediate value (low bit set) skips the increment; an always-boxed type
    /// omits the guard entirely. Leaves the builder in the continuation block.
    fn emit_rc_incr(&mut self, local: LocalId, tag_check: bool) {
        let cell = self.use_var(local);
        self.emit_rc_incr_value(cell, tag_check);
    }

    /// Value-keyed core of [`Self::emit_rc_incr`]: increments `cell`'s reference
    /// count in place (with the optional immediate tag-check). Used both for a
    /// local dup and to dup a value with no backing local — an element read from an
    /// array slot. Leaves the builder in the continuation block.
    fn emit_rc_incr_value(&mut self, cell: Value, tag_check: bool) {
        if self.immortal_values.contains_key(&cell) {
            return;
        }
        self.unique_float_cells.remove(&cell);
        if !tag_check {
            self.increment_boxed_rc(cell);
            return;
        }
        let incr_b = self.builder.create_block();
        let cont_b = self.builder.create_block();
        // An immediate has its low bit set; a boxed value has it clear.
        let bit = self.builder.ins().band_imm(cell, 1);
        self.builder.ins().brif(bit, cont_b, &[], incr_b, &[]);

        self.builder.switch_to_block(incr_b);
        self.builder.seal_block(incr_b);
        self.increment_boxed_rc(cell);
        self.builder.ins().jump(cont_b, &[]);

        self.builder.switch_to_block(cont_b);
        self.builder.seal_block(cont_b);
    }

    fn increment_boxed_rc(&mut self, cell: Value) {
        let raw =
            self.builder.ins().load(types::I64, MemFlags::trusted(), cell, rt::RC_OFFSET as i32);
        let high = self.builder.ins().ushr_imm(raw, rt::MAX_REFCOUNT.trailing_zeros() as i64);
        let special = self.builder.ins().band_imm(high, 7);
        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(slow);
        self.builder.ins().brif(special, slow, &[], fast, &[]);
        self.builder.switch_to_block(fast);
        self.builder.seal_block(fast);
        let next = self.builder.ins().iadd_imm(raw, 1);
        self.store_field(cell, rt::RC_OFFSET, next);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(slow);
        self.builder.seal_block(slow);
        self.call1("fai_dup", cell);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
    }

    /// Emits the inlined decrement of a boxed value `local` and runs `dead` (which
    /// reclaims the cell) when the count reaches zero. When `tag_check`, an
    /// immediate value skips the whole sequence; an always-boxed type omits the
    /// guard. Leaves the builder in the continuation block.
    fn emit_rc_dec_then(
        &mut self,
        local: LocalId,
        tag_check: bool,
        dead: impl FnOnce(&mut Self, Value),
    ) {
        let cell = self.use_var(local);
        let special =
            self.niche_local(local).is_some() || self.var_ty(local).is_none_or(may_be_immortal);
        self.emit_rc_dec_then_value(cell, tag_check, special, dead);
    }

    /// Value-keyed core of [`Self::emit_rc_dec_then`]: decrements `cell` and runs
    /// `dead` when it reaches zero. Used both for a local drop and to release a
    /// value with no backing local — the old element overwritten by an in-place
    /// array `set`. Leaves the builder in the continuation block.
    fn emit_rc_dec_then_value(
        &mut self,
        cell: Value,
        tag_check: bool,
        special: bool,
        dead: impl FnOnce(&mut Self, Value),
    ) {
        if self.immortal_values.contains_key(&cell) {
            return;
        }
        let cont_b = self.builder.create_block();
        let dead_b = self.builder.create_block();

        // Optional immediate guard: an immediate (low bit set) carries no count.
        if tag_check {
            let dec_b = self.builder.create_block();
            let bit = self.builder.ins().band_imm(cell, 1);
            self.builder.ins().brif(bit, cont_b, &[], dec_b, &[]);
            self.builder.switch_to_block(dec_b);
            self.builder.seal_block(dec_b);
        }

        // Decrement the reference count in place, then branch on whether dead.
        let rc_off = i32::try_from(rt::RC_OFFSET).expect("rc offset");
        let rc = self.builder.ins().load(types::I64, MemFlags::trusted(), cell, rc_off);
        if special {
            let flags = self.builder.ins().ushr_imm(rc, rt::IMMORTAL_RC.trailing_zeros() as i64);
            let flags = self.builder.ins().band_imm(flags, 3);
            let slow = self.builder.create_block();
            let normal = self.builder.create_block();
            self.builder.set_cold_block(slow);
            self.builder.ins().brif(flags, slow, &[], normal, &[]);
            self.builder.switch_to_block(slow);
            self.builder.seal_block(slow);
            self.call_drop(cell);
            self.builder.ins().jump(cont_b, &[]);
            self.builder.switch_to_block(normal);
            self.builder.seal_block(normal);
        }
        let dec = self.builder.ins().iadd_imm(rc, -1);
        self.builder.ins().store(MemFlags::trusted(), dec, cell, rc_off);
        let shift = 64 - rt::MAX_REFCOUNT.trailing_zeros();
        let low = self.builder.ins().ishl_imm(rc, i64::from(shift));
        let is_dead = self.builder.ins().icmp_imm(IntCC::Equal, low, (1u64 << shift) as i64);
        self.builder.ins().brif(is_dead, dead_b, &[], cont_b, &[]);

        self.builder.switch_to_block(dead_b);
        self.builder.seal_block(dead_b);
        dead(self, cell);
        self.builder.ins().jump(cont_b, &[]);

        self.builder.switch_to_block(cont_b);
        self.builder.seal_block(cont_b);
    }

    /// Inlines the release of a known monomorphic, fixed-shape data cell (`local`,
    /// a boxed closed-record or tuple value with the given per-field drop classes,
    /// always boxed so no tag-check is needed): when its count reaches zero,
    /// release each boxed field at its constant offset (immediate fields are a
    /// no-op, so they are omitted) and free the cell directly.
    ///
    /// Releasing each boxed child through `fai_drop` (rather than recursing the
    /// inlining) keeps deep structures iterative and the emitted code small. The
    /// cell is freed last: the heap is acyclic, so dropping a child can never
    /// reach the parent, and the field pointers are loaded before the free.
    fn emit_inline_drop(&mut self, local: LocalId, fields: &[FieldDrop]) {
        let cell = self.use_var(local);
        self.emit_inline_drop_value(cell, fields);
    }

    /// Value-keyed core of [`Self::emit_inline_drop`]: releases the fixed-shape
    /// cell `cell`. Used both for a local drop and to release a value with no
    /// backing local — a record/tuple old element overwritten by an array `set`.
    fn emit_inline_drop_value(&mut self, cell: Value, fields: &[FieldDrop]) {
        if fields.len() <= 8 {
            self.data_offsets.insert(cell, rt::COMPACT_FIELDS_OFFSET);
        }
        self.emit_rc_dec_then_value(cell, false, false, |s, cell| {
            for (i, class) in fields.iter().enumerate() {
                if matches!(class, FieldDrop::Immediate) {
                    continue;
                }
                let known = s.known_scalar_slot(cell, FieldIndex::Const(i as u32));
                if known == Some(true) {
                    continue;
                }
                if matches!(class, FieldDrop::Dynamic) && known.is_none() {
                    let slot = s.builder.ins().iconst(types::I64, i as i64);
                    let compact =
                        s.data_offsets.get(&cell).map(|o| *o == rt::COMPACT_FIELDS_OFFSET);
                    let scalar = data_slot_is_scalar(&mut s.builder, cell, slot, compact);
                    let drop_b = s.builder.create_block();
                    let next_b = s.builder.create_block();
                    s.builder.ins().brif(scalar, next_b, &[], drop_b, &[]);
                    s.builder.switch_to_block(drop_b);
                    s.builder.seal_block(drop_b);
                    let address = s.field_slot_addr(cell, FieldIndex::Const(i as u32));
                    let field = s.builder.ins().load(types::I64, MemFlags::trusted(), address, 0);
                    s.call_drop(field);
                    s.builder.ins().jump(next_b, &[]);
                    s.builder.switch_to_block(next_b);
                    s.builder.seal_block(next_b);
                } else {
                    let address = s.field_slot_addr(cell, FieldIndex::Const(i as u32));
                    let field = s.builder.ins().load(types::I64, MemFlags::trusted(), address, 0);
                    s.call_drop(field);
                }
            }
            let free = s.runtime("fai_free", 1, false);
            s.builder.ins().call(free, &[cell]);
        });
    }

    /// Duplicates a uniform-representation value `v` of static type `ty` inline,
    /// for a value with no backing local — an element read from a borrowed array
    /// slot whose returned reference must outlive the array's drop. Mirrors
    /// [`Self::dup_local`]/[`dup_class`]: a no-op for an immediate, an
    /// unconditional increment for an always-boxed value, else a tag-checked one.
    fn dup_value(&mut self, v: Value, ty: &Ty) {
        match dup_class(ty) {
            DupPlan::NoOp => {}
            DupPlan::Incr { tag_check } => {
                // Concurrent: route to the branchful runtime dup (see `dup_local`).
                if self.concurrent {
                    self.counted_call(v, tag_check, may_be_immortal(ty), Self::call_dup);
                } else {
                    self.emit_rc_incr_value(v, tag_check);
                }
            }
        }
    }

    /// Releases a uniform-representation value `v` of static type `ty` inline, for
    /// a value with no backing local — the old element overwritten by an in-place
    /// array `set`. Uses [`uniform_drop_class`] (which, unlike [`drop_class`],
    /// treats a `Float` as the boxed cell it is in a slot rather than a scalar): a
    /// no-op for an immediate, an inlined leaf/fixed-cell/data release, or a
    /// tag-checked runtime drop for an unknown type (so an immediate element — e.g.
    /// an `Int` behind a type variable in a generic `set` — skips the call).
    fn drop_value(&mut self, v: Value, ty: &Ty) {
        let plan = uniform_drop_class(ty);
        if self.concurrent && !matches!(plan, DropPlan::NoOp) {
            self.counted_call(v, !is_always_boxed_ty(ty), may_be_immortal(ty), Self::call_drop);
            return;
        }
        match plan {
            DropPlan::NoOp => {}
            DropPlan::Fixed(fields) => self.emit_inline_drop_value(v, &fields),
            DropPlan::Leaf { tag_check } => {
                self.emit_rc_dec_then_value(v, tag_check, may_be_immortal(ty), |s, cell| {
                    let free = s.runtime("fai_free", 1, false);
                    s.builder.ins().call(free, &[cell]);
                });
            }
            DropPlan::Data { tag_check } => {
                self.emit_rc_dec_then_value(v, tag_check, may_be_immortal(ty), |s, cell| {
                    let f = s.runtime("fai_drop_dead", 1, false);
                    s.builder.ins().call(f, &[cell]);
                });
            }
            DropPlan::Runtime => {
                // An unknown type: guard the runtime drop with an immediate
                // tag-check so a generic immediate element (an `Int` behind a type
                // variable in a generic `set`) skips the call entirely.
                self.counted_call(v, true, false, Self::call_drop);
            }
        }
    }

    fn expr(&mut self, e: &CExpr) -> Value {
        if let Some(body) = self.ownership_prefix(e) {
            return self.expr(body);
        }
        match &e.kind {
            ExprKind::Lit(lit) => self.literal(lit, &e.ty),
            ExprKind::Local(local) => {
                if let Some(value) = self.pending_booleans.remove(local) {
                    let result = self.expr(&value);
                    self.bce_transfer(*local, &value);
                    result
                } else {
                    self.use_var(*local)
                }
            }
            ExprKind::Global(def) => self.global_value(*def, &e.ty),
            ExprKind::Prim { op, args } => self.prim(*op, args, &e.ty),
            ExprKind::Foreign { symbol, args, marshalled } => {
                self.foreign(symbol.as_str(), args, *marshalled, &e.ty)
            }
            ExprKind::App { func, args, reuse, alloc } => {
                self.application(func, args, reuse, *alloc, &e.ty)
            }
            ExprKind::If { cond, then, els } => self.conditional(cond, then, els),
            ExprKind::Let { local, value, body } => {
                if let Some(next) = self.fold_callback_comparison(*local, value, body) {
                    return self.expr(next);
                }
                if self.forward_boolean(*local, value, body) {
                    return self.expr(body);
                }
                self.bind_let(*local, value);
                self.expr(body)
            }
            ExprKind::MakeClosure { func, captures, alloc } => {
                self.make_closure(*func, captures, *alloc)
            }
            ExprKind::MakeData { tag, args, reuse, scalars, niche } => {
                self.make_data(*tag, args, *reuse, *scalars, *niche)
            }
            // A `LetMany` binds a call's or local expression's result components, then
            // continues. A `Spread` in a value position (rare — SROA normally
            // materializes at boxed sinks) reassembles its components into a cell.
            ExprKind::LetMany { locals, value, body } => {
                self.bind_letmany(locals, value);
                self.expr(body)
            }
            ExprKind::Spread { components } => {
                let scalars = fai_core::ir::scalar_field_mask(
                    components.iter().map(|component| &component.ty),
                );
                self.make_data(0, components, None, scalars, None)
            }
            ExprKind::DataTag { base, niche } => self.data_tag(base, *niche, &e.ty),
            ExprKind::DataField { base, index, scalar, niche } => {
                self.data_field(base, *index, *scalar, *niche, &e.ty)
            }
            ExprKind::Reset { value, token, body } => {
                let tok = self.reset_data(value);
                self.define_var(*token, tok);
                self.expr(body)
            }
            ExprKind::FreeReuse { token, body } => {
                // A branch that builds nothing into the token frees its held cell.
                let tok = self.use_var(*token);
                let f = self.runtime("fai_free_reuse", 1, false);
                self.builder.ins().call(f, &[tok]);
                self.expr(body)
            }
            ExprKind::Dup { local, body } => {
                // The dup is inlined per the local's static type; see `dup_local`
                // (immediate no-op / unconditional / tag-checked increment).
                self.dup_local(*local);
                self.expr(body)
            }
            ExprKind::Drop { local, body } => {
                // Release the local *before* its continuation. Reference counting
                // only drops a value that is dead in `body` (the soundness
                // interpreter verifies exactly this), so dropping first is correct
                // and releases the value as early as the model intends — matching
                // the tail path (`expr_tail`) and `Reset`. Dropping after `body`
                // would keep a matched cell (and any boxed field projected from it,
                // e.g. an `Array` threaded through a tuple-returning recursive sort)
                // shared across the continuation, defeating in-place mutation. See
                // `drop_local` for the immediate / inlined-cell / runtime choice.
                self.drop_local(*local);
                self.expr(body)
            }
            ExprKind::Join { params, body } => self.join(params, body, &e.ty),
            ExprKind::HoleStart { hole, body } => {
                // The result slot holds the head of the spine being built; the hole
                // (destination) starts pointing at it. Both live for the loop.
                let slot = self.builder.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    8,
                    3,
                ));
                let ptr = self.ptr();
                let addr = self.builder.ins().stack_addr(ptr, slot, 0);
                self.result_slot = Some(addr);
                self.define_var(*hole, addr);
                self.expr(body)
            }
            ExprKind::HoleFill { hole, cell, field } => self.hole_fill(*hole, cell, *field),
            // `Recur`/`HoleClose` are terminal and only appear in a `Join` body,
            // translated through `expr_tail`.
            ExprKind::Recur { .. } | ExprKind::HoleClose { .. } => {
                unreachable!("tail-only node reached non-tail code generation")
            }
            ExprKind::Error => {
                // An impossible match fallthrough must never fabricate a value
                // of the result type. Keep the emitter's continuation in a dead
                // block so enclosing expressions can still form their merges.
                self.builder.ins().trap(TrapCode::unwrap_user(1));
                self.unreachable_value()
            }
        }
    }

    fn literal(&mut self, lit: &Lit, ty: &Ty) -> Value {
        match lit {
            Lit::Int(n) => {
                if matches!(ty, Ty::Con(Con::Int)) {
                    // A monomorphic `Int` literal is a raw untagged `i64` — no tag and
                    // no boxing, even beyond the 63-bit immediate range (it is
                    // tagged/boxed only where it crosses a uniform slot).
                    let v = self.builder.ins().iconst(types::I64, *n);
                    self.mark_raw(v)
                } else if fits_immediate(*n) {
                    // An erased/uniform context (e.g. a mutual-recursion combined
                    // function): the tagged immediate, the uniform representation.
                    self.builder.ins().iconst(types::I64, (n << 1) | 1)
                } else {
                    let raw = self.builder.ins().iconst(types::I64, *n);
                    self.call1("fai_box_int", raw)
                }
            }
            Lit::Bool(b) => {
                let v = if *b { 3 } else { 1 };
                let tagged = self.builder.ins().iconst(types::I64, v);
                let predicate = self.builder.ins().iconst(types::I8, i64::from(*b));
                self.bool_predicates.insert(tagged, predicate);
                tagged
            }
            Lit::Float(bits) => {
                // A monomorphic `Float` literal is an unboxed `f64`; it is boxed
                // only if it flows into a uniform slot (handled at that boundary).
                self.builder.ins().f64const(Ieee64::with_bits(*bits))
            }
            Lit::Char(c) => {
                // A code point is an immediate, tagged like `Int`/`Bool`: it
                // always fits the 63-bit payload, so no boxing is needed.
                self.builder.ins().iconst(types::I64, ((*c as i64) << 1) | 1)
            }
            Lit::Unit => self.builder.ins().iconst(types::I64, rt::FAI_UNIT),
            Lit::Str(bytes) => self.string_literal(bytes),
        }
    }

    /// Builds a data value: a nullary constructor is an immediate carrying its
    /// tag; an n-ary one builds `{ tag, fields… }` from the pool or runtime — into a reuse
    /// token's memory in place when one is supplied (and the right size), else
    /// freshly allocated. The reuse pass never attaches a token to a nullary
    /// constructor (which allocates nothing).
    ///
    /// `scalars` marks which fields are stored as a raw unboxed `f64` rather than a
    /// uniform word. A scalar field's value is written as its raw bits (no boxing),
    /// and the cell carries a per-shape descriptor with that bitmap so the generic
    /// runtime walkers handle the raw slots; an all-uniform cell (bitmap zero) keeps
    /// the shared descriptor and the plain build.
    fn make_data(
        &mut self,
        tag: u32,
        args: &[CExpr],
        reuse: Option<LocalId>,
        scalars: u64,
        niche: Option<NicheKind>,
    ) -> Value {
        // A niche `Some` (either scheme) is its payload in uniform representation —
        // no wrapper cell.
        if let Some(k) = niche
            && !args.is_empty()
        {
            debug_assert!(reuse.is_none(), "a niche `Some` allocates nothing to reuse");
            let v = self.expr_boxed(&args[0]);
            // Preserve the payload's SSA interpretation for any live aliases.
            // The bits are unchanged, and Cranelift removes this identity op
            // after the emitter has finished representation tracking.
            let some = self.builder.ins().iadd_imm(v, 0);
            return self.mark_niche(some, k);
        }
        if args.is_empty() {
            debug_assert!(reuse.is_none(), "nullary constructor cannot reuse a cell");
            // A niche `None`: Scheme A is the nullary immediate `1` (the standard
            // encoding); Scheme B is the shared sentinel — its relocatable address,
            // not a runtime call. The sentinel is immortal and never
            // reference-counted, so a `None` is the bare address (no `dup`).
            if niche == Some(NicheKind::B) {
                let s = self.runtime_data_addr("FAI_NONE_VALUE");
                self.literal_none.insert(s);
                return self.mark_niche(s, NicheKind::B);
            }
            let imm = (i64::from(tag) << 1) | 1;
            let v = self.builder.ins().iconst(types::I64, imm);
            if niche == Some(NicheKind::A) {
                self.literal_none.insert(v);
                return self.mark_niche(v, NicheKind::A);
            }
            return v;
        }
        // A scalar field is written as raw `f64` bits; a uniform field is boxed in.
        let vals: Vec<Value> = args
            .iter()
            .enumerate()
            .map(|(i, a)| {
                if i < 64 && scalars & (1u64 << i) != 0 {
                    let v = self.expr(a);
                    self.float_field_bits(v)
                } else {
                    self.expr_boxed(a)
                }
            })
            .collect();
        let count = vals.len();
        // Scheduled code uses the runtime count protocol, which handles
        // immortal data and numeric boxes. Serial fixed-shape drops can omit
        // that guard. A destination-passing loop writes into its new cells.
        if self.concurrent
            && self.result_slot.is_none()
            && reuse.is_none()
            && scalars == 0
            && let Some(result) = self.literal_cell(tag, &vals)
        {
            self.record_data_layout(result, tag, count, 0);
            return result;
        }
        // In concurrent code the allocating worker must be chosen after all
        // arguments have run. Pass the complete header and small uniform
        // payloads directly to the runtime, without an argument array.
        if self.concurrent
            && scalars == 0
            && let Some(entry) = compact_constructor(count, reuse.is_some())
            && let Some(metadata) = rt::compact_data_metadata(tag, count, 0)
        {
            let header = self.builder.ins().iconst(types::I64, (metadata | 1) as i64);
            // Compiler-side scratch only: the native call receives individual
            // SSA operands in the order [optional token, header, fields...].
            let mut args = [header; 6];
            args[2..2 + count].copy_from_slice(&vals);
            let first = if let Some(token) = reuse {
                args[0] = self.use_var(token);
                0
            } else {
                1
            };
            let args = &args[first..2 + count];
            let f = self.runtime(entry, args.len(), true);
            let call = self.builder.ins().call(f, args);
            let result = self.builder.inst_results(call)[0];
            self.record_data_layout(result, tag, count, scalars);
            return result;
        }
        // A scalar-bearing cell carries a per-shape descriptor; an all-uniform cell
        // uses the shared descriptor (the plain runtime entry points).
        let desc = if scalars != 0 { Some(self.data_descriptor(scalars)) } else { None };
        if let Some(token) = reuse
            && !self.concurrent
            && count <= MAX_INLINE_DROP_BOXED_FIELDS
        {
            let token = self.use_var(token);
            let result = self.reuse_data_inline(token, tag, &vals, desc, scalars);
            self.record_data_layout(result, tag, count, scalars);
            return result;
        }
        if reuse.is_none() && !self.concurrent && inline_data_fields(count) {
            let result = self.fresh_data_inline(tag, &vals, desc, scalars);
            self.record_data_layout(result, tag, count, scalars);
            return result;
        }
        let ptr = self.spill(&vals);
        let tag_v = self.builder.ins().iconst(types::I64, i64::from(tag));
        let n_v = self.builder.ins().iconst(types::I64, count as i64);
        let result = match (reuse, desc) {
            (Some(token), Some(desc)) => {
                let tok = self.use_var(token);
                let f = self.runtime("fai_reuse_scalar", 5, true);
                let call = self.builder.ins().call(f, &[desc, tok, tag_v, n_v, ptr]);
                self.builder.inst_results(call)[0]
            }
            (Some(token), None) => {
                let tok = self.use_var(token);
                let f = self.runtime("fai_reuse", 4, true);
                let call = self.builder.ins().call(f, &[tok, tag_v, n_v, ptr]);
                self.builder.inst_results(call)[0]
            }
            (None, Some(desc)) => {
                let f = self.runtime("fai_make_data_scalar", 4, true);
                let call = self.builder.ins().call(f, &[desc, tag_v, n_v, ptr]);
                self.builder.inst_results(call)[0]
            }
            (None, None) => {
                let f = self.runtime("fai_make_data", 3, true);
                let call = self.builder.ins().call(f, &[tag_v, n_v, ptr]);
                self.builder.inst_results(call)[0]
            }
        };
        self.record_data_layout(result, tag, count, scalars);
        result
    }

    fn record_data_layout(&mut self, value: Value, tag: u32, count: usize, scalars: u64) {
        self.data_layouts.insert(value, scalars);
        self.data_offsets.insert(value, rt::data_header_size(tag, count, scalars));
    }

    fn initialize_data_header(
        &mut self,
        cell: Value,
        tag: u32,
        count: usize,
        scalars: u64,
        desc: Option<Value>,
    ) -> usize {
        let offset = rt::data_header_size(tag, count, scalars);
        if let Some(metadata) = rt::compact_data_metadata(tag, count, scalars) {
            let header = self.builder.ins().iconst(types::I64, (metadata | 1) as i64);
            self.store_field(cell, rt::RC_OFFSET, header);
        } else {
            let one = self.builder.ins().iconst(types::I64, 1);
            let descriptor = desc.unwrap_or_else(|| self.runtime_data_addr("FAI_DATA_DESC"));
            let bytes = self.builder.ins().iconst(types::I64, (offset + count * 8) as i64);
            let tag = self.builder.ins().iconst(types::I64, i64::from(tag));
            self.store_field(cell, rt::RC_OFFSET, one);
            self.store_field(cell, rt::DESC_OFFSET, descriptor);
            self.store_field(cell, rt::SIZE_OFFSET, bytes);
            self.store_field(cell, rt::DATA_TAG_OFFSET, tag);
        }
        offset
    }

    fn data_allocation_size(&mut self, cell: Value) -> Value {
        let header = self.builder.ins().atomic_load(types::I64, MemFlags::trusted(), cell);
        let compact = self.builder.ins().icmp_imm(IntCC::SignedLessThan, header, 0);
        let small = self.builder.create_block();
        let legacy = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.append_block_param(done, types::I64);
        self.builder.ins().brif(compact, small, &[], legacy, &[]);
        self.builder.switch_to_block(small);
        self.builder.seal_block(small);
        let count = self.builder.ins().ushr_imm(header, rt::COMPACT_FIELDS_SHIFT as i64);
        let count = self.builder.ins().band_imm(count, 15);
        let bytes = self.builder.ins().imul_imm(count, 8);
        let size = self.builder.ins().iadd_imm(bytes, rt::COMPACT_FIELDS_OFFSET as i64);
        self.builder.ins().jump(done, &[size.into()]);
        self.builder.switch_to_block(legacy);
        self.builder.seal_block(legacy);
        let size =
            self.builder.ins().load(types::I64, MemFlags::trusted(), cell, rt::SIZE_OFFSET as i32);
        self.builder.ins().jump(done, &[size.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        self.builder.block_params(done)[0]
    }

    fn boxed_data_tag(&mut self, cell: Value) -> Value {
        let header = self.builder.ins().atomic_load(types::I64, MemFlags::trusted(), cell);
        if self.data_offsets.get(&cell) == Some(&rt::COMPACT_FIELDS_OFFSET) {
            let bits = self.builder.ins().ushr_imm(header, rt::COMPACT_TAG_SHIFT as i64);
            return self.builder.ins().band_imm(bits, 2047);
        }
        let compact = self.builder.ins().icmp_imm(IntCC::SignedLessThan, header, 0);
        let small = self.builder.create_block();
        let legacy = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.append_block_param(done, types::I64);
        self.builder.ins().brif(compact, small, &[], legacy, &[]);
        self.builder.switch_to_block(small);
        self.builder.seal_block(small);
        let bits = self.builder.ins().ushr_imm(header, rt::COMPACT_TAG_SHIFT as i64);
        let tag = self.builder.ins().band_imm(bits, 2047);
        self.builder.ins().jump(done, &[tag.into()]);
        self.builder.switch_to_block(legacy);
        self.builder.seal_block(legacy);
        let tag = self.builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            cell,
            rt::DATA_TAG_OFFSET as i32,
        );
        self.builder.ins().jump(done, &[tag.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        self.builder.block_params(done)[0]
    }

    /// Constructs a small data cell directly from a pooled block. A tail loop
    /// caches its pool base at entry; a branch-only allocation fetches it here so
    /// recursive leaf cases pay no lookup. Empty pools retain the constructor ABI.
    fn fresh_data_inline(
        &mut self,
        tag: u32,
        fields: &[Value],
        desc: Option<Value>,
        scalars: u64,
    ) -> Value {
        let pool = self.pool_heads_base.unwrap_or_else(|| {
            let function = self.runtime("fai_pool_heads", 0, true);
            let call = self.builder.ins().call(function, &[]);
            self.builder.inst_results(call)[0]
        });
        let size = (rt::data_header_size(tag, fields.len(), scalars) + fields.len() * 8) as i64;
        let slot = self.builder.ins().iadd_imm(pool, size);
        let cell = self.builder.ins().load(types::I64, MemFlags::trusted(), slot, 0);
        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(slow);
        self.builder.append_block_param(done, types::I64);
        self.builder.ins().brif(cell, fast, &[], slow, &[]);
        self.builder.switch_to_block(fast);
        self.builder.seal_block(fast);
        let next = self.builder.ins().load(types::I64, MemFlags::trusted(), cell, 0);
        self.builder.ins().store(MemFlags::trusted(), next, slot, 0);
        let offset = self.initialize_data_header(cell, tag, fields.len(), scalars, desc);
        for (index, &value) in fields.iter().enumerate() {
            self.store_field(cell, offset + index * 8, value);
        }
        let bytes = self.builder.ins().iconst(types::I64, size);
        self.note_inline_alloc(bytes);
        self.builder.ins().jump(done, &[cell.into()]);
        self.builder.switch_to_block(slow);
        self.builder.seal_block(slow);
        let values = self.spill(fields);
        let tag = self.builder.ins().iconst(types::I64, i64::from(tag));
        let count = self.builder.ins().iconst(types::I64, fields.len() as i64);
        let call = if let Some(desc) = desc {
            let function = self.runtime("fai_make_data_scalar", 4, true);
            self.builder.ins().call(function, &[desc, tag, count, values])
        } else {
            let function = self.runtime("fai_make_data", 3, true);
            self.builder.ins().call(function, &[tag, count, values])
        };
        let allocated = self.builder.inst_results(call)[0];
        self.builder.ins().jump(done, &[allocated.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        self.builder.block_params(done)[0]
    }

    /// Resets a bounded data cell without entering the runtime on the unique
    /// path. Shared, immediate, wide, and unknown values retain the generic path.
    fn reset_data(&mut self, value: &CExpr) -> Value {
        let cell = self.expr(value);
        // Reset operands introduced by ownership analysis can carry Error as a
        // marker type; their typed uses still record the local's real shape.
        let ty = match value.kind {
            ExprKind::Local(id) => self.var_ty(id).unwrap_or(&value.ty),
            _ => &value.ty,
        };
        let list = is_list_ty(ty);
        let fields = if list {
            Some(vec![FieldDrop::Boxed, FieldDrop::Boxed])
        } else {
            fixed_shape_drop(ty, MAX_INLINE_DROP_BOXED_FIELDS)
                .filter(|f| !f.is_empty() && f.len() <= MAX_INLINE_DROP_BOXED_FIELDS)
        };
        let Some(fields) = fields.filter(|_| !self.concurrent) else {
            return self.call1("fai_drop_reuse", cell);
        };
        if self.unique_float_cells.remove(&cell) {
            let header = self.builder.ins().load(types::I64, MemFlags::trusted(), cell, 0);
            let reset = self.builder.ins().band_imm(header, !(rt::RC_STATE_MASK as i64));
            self.store_field(cell, rt::RC_OFFSET, reset);
            self.token_sizes.insert(cell, rt::COMPACT_FIELDS_OFFSET + fields.len() * 8);
            self.unique_float_cells.insert(cell);
            return cell;
        }
        self.data_offsets.insert(cell, rt::COMPACT_FIELDS_OFFSET);
        if list {
            self.data_layouts.insert(cell, 0);
        }
        let inspect = self.builder.create_block();
        let unique = self.builder.create_block();
        let slow = self.builder.create_block();
        self.builder.set_cold_block(slow);
        let done = self.builder.create_block();
        self.builder.append_block_param(done, types::I64);
        if list {
            let immediate = self.builder.ins().band_imm(cell, 1);
            let null = self.builder.ins().iconst(types::I64, 0);
            self.builder.ins().brif(immediate, done, &[null.into()], inspect, &[]);
        } else {
            self.builder.ins().jump(inspect, &[]);
        }
        self.builder.switch_to_block(inspect);
        self.builder.seal_block(inspect);
        let rc =
            self.builder.ins().load(types::I64, MemFlags::trusted(), cell, rt::RC_OFFSET as i32);
        let state = self.builder.ins().band_imm(rc, rt::RC_STATE_MASK as i64);
        let reusable = self.builder.ins().icmp_imm(IntCC::Equal, state, 1);
        self.builder.ins().brif(reusable, unique, &[], slow, &[]);
        self.builder.switch_to_block(unique);
        self.builder.seal_block(unique);
        let metadata = self.builder.ins().band_imm(rc, !(rt::RC_STATE_MASK as i64));
        self.store_field(cell, rt::RC_OFFSET, metadata);
        for (i, class) in fields.iter().enumerate() {
            if matches!(class, FieldDrop::Immediate) {
                continue;
            }
            let known = self.known_scalar_slot(cell, FieldIndex::Const(i as u32));
            if known == Some(true) {
                continue;
            }
            if matches!(class, FieldDrop::Dynamic) && known.is_none() {
                let slot = self.builder.ins().iconst(types::I64, i as i64);
                let compact = self.data_offsets.get(&cell).map(|o| *o == rt::COMPACT_FIELDS_OFFSET);
                let scalar = data_slot_is_scalar(&mut self.builder, cell, slot, compact);
                let release = self.builder.create_block();
                let next = self.builder.create_block();
                self.builder.ins().brif(scalar, next, &[], release, &[]);
                self.builder.switch_to_block(release);
                self.builder.seal_block(release);
                self.release_reset_field(cell, i);
                self.builder.ins().jump(next, &[]);
                self.builder.switch_to_block(next);
                self.builder.seal_block(next);
            } else {
                self.release_reset_field(cell, i);
            }
        }
        self.builder.ins().jump(done, &[cell.into()]);
        self.builder.switch_to_block(slow);
        self.builder.seal_block(slow);
        let token = self.call1("fai_drop_reuse", cell);
        self.builder.ins().jump(done, &[token.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        let token = self.builder.block_params(done)[0];
        if self.float_layout_versioned {
            self.token_sizes.insert(token, rt::COMPACT_FIELDS_OFFSET + fields.len() * 8);
        }
        token
    }

    /// Releases one uniform child of a reset cell. A dying child's descendants
    /// still drain iteratively in the runtime; shared counts and immortals use
    /// the runtime's count protocol as well.
    fn release_reset_field(&mut self, cell: Value, index: usize) {
        let address = self.field_slot_addr(cell, FieldIndex::Const(index as u32));
        let field = self.builder.ins().load(types::I64, MemFlags::trusted(), address, 0);
        self.emit_rc_dec_then_value(field, true, true, |s, dead| {
            let f = s.runtime("fai_drop_dead", 1, false);
            s.builder.ins().call(f, &[dead]);
        });
    }

    /// Rebuilds directly into a size-matched token. A missing token uses the
    /// ordinary inline pool; only wrong-sized storage takes the reuse runtime.
    fn reuse_data_inline(
        &mut self,
        token: Value,
        tag: u32,
        fields: &[Value],
        desc: Option<Value>,
        scalars: u64,
    ) -> Value {
        let desired = rt::data_header_size(tag, fields.len(), scalars) + fields.len() * 8;
        if self.unique_float_cells.remove(&token) && self.token_sizes.get(&token) == Some(&desired)
        {
            let offset = self.initialize_data_header(token, tag, fields.len(), scalars, desc);
            for (index, &value) in fields.iter().enumerate() {
                self.store_field(token, offset + index * 8, value);
            }
            return token;
        }
        let size_check = self.builder.create_block();
        let rebuild = self.builder.create_block();
        let fresh = self.builder.create_block();
        let slow = self.builder.create_block();
        self.builder.set_cold_block(slow);
        let done = self.builder.create_block();
        self.builder.append_block_param(done, types::I64);
        self.builder.ins().brif(token, size_check, &[], fresh, &[]);
        self.builder.switch_to_block(size_check);
        self.builder.seal_block(size_check);
        if let Some(&size) = self.token_sizes.get(&token) {
            self.builder.ins().jump(if size == desired { rebuild } else { slow }, &[]);
        } else {
            let size = self.data_allocation_size(token);
            let matches = self.builder.ins().icmp_imm(IntCC::Equal, size, desired as i64);
            self.builder.ins().brif(matches, rebuild, &[], slow, &[]);
        }
        self.builder.switch_to_block(rebuild);
        self.builder.seal_block(rebuild);
        let offset = self.initialize_data_header(token, tag, fields.len(), scalars, desc);
        for (index, &value) in fields.iter().enumerate() {
            self.store_field(token, offset + index * 8, value);
        }
        self.builder.ins().jump(done, &[token.into()]);
        self.builder.switch_to_block(fresh);
        self.builder.seal_block(fresh);
        let allocated = self.fresh_data_inline(tag, fields, desc, scalars);
        self.builder.ins().jump(done, &[allocated.into()]);
        self.builder.switch_to_block(slow);
        self.builder.seal_block(slow);
        let values = self.spill(fields);
        let tag = self.builder.ins().iconst(types::I64, i64::from(tag));
        let count = self.builder.ins().iconst(types::I64, fields.len() as i64);
        let call = if let Some(desc) = desc {
            let function = self.runtime("fai_reuse_scalar", 5, true);
            self.builder.ins().call(function, &[desc, token, tag, count, values])
        } else {
            let function = self.runtime("fai_reuse", 4, true);
            self.builder.ins().call(function, &[token, tag, count, values])
        };
        let value = self.builder.inst_results(call)[0];
        self.builder.ins().jump(done, &[value.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        self.builder.block_params(done)[0]
    }

    /// Coerces an owned value into the raw `f64` bits stored in a scalar field
    /// slot: an unboxed `f64` is bit-reinterpreted; a boxed `Float` (a generic
    /// value flowing into a concrete scalar field, e.g. a generated test value) has
    /// its bits read and its box released.
    fn float_field_bits(&mut self, v: Value) -> Value {
        if self.is_f64(v) {
            self.f64_to_i64(v)
        } else {
            let off = i32::try_from(rt::FLOAT_VALUE_OFFSET).expect("float value offset");
            let bits = self.builder.ins().load(types::I64, MemFlags::trusted(), v, off);
            self.call_drop(v);
            bits
        }
    }

    /// Emits (once per scalar bitmap) a static data descriptor
    /// `{ kind = Data, scalar_bitmap, name = null }` and yields its address.
    fn data_descriptor(&mut self, bitmap: u64) -> Value {
        let ptr = self.ptr();
        let data_id = if let Some(&id) = self.descriptors.get(&bitmap) {
            id
        } else {
            let name = format!("{}__fn{}__desc{bitmap}", self.base, self.fn_index);
            // Layout mirrors `fai_runtime::Descriptor` (repr C):
            // kind: u64, scalar_bitmap: u64, name_ptr: usize, name_len: usize.
            let mut bytes = vec![0u8; 32];
            bytes[0..8].copy_from_slice(&rt::KIND_DATA.to_le_bytes());
            bytes[8..16].copy_from_slice(&bitmap.to_le_bytes());
            // name_ptr / name_len stay zero (a generated descriptor has no name).
            let id = self
                .module
                .declare_data(&name, Linkage::Local, false, false)
                .expect("declare descriptor");
            let mut desc = DataDescription::new();
            desc.define(bytes.into_boxed_slice());
            desc.set_align(8);
            self.module.define_data(id, &desc).expect("define descriptor");
            self.descriptors.insert(bitmap, id);
            id
        };
        let gv = self.module.declare_data_in_func(data_id, self.builder.func);
        self.builder.ins().symbol_value(ptr, gv)
    }

    /// The raw slot index of a row-polymorphic field: the statically known
    /// preceding-field count plus the offset-evidence local's value. Evidence is
    /// normally a tagged immediate (untagged here); a raw evidence local (a captured
    /// evidence used as `Int` in a nested lambda) is read directly.
    fn evidence_slot(&mut self, off: u32, evidence: LocalId) -> Value {
        let ev = self.use_var(evidence);
        let base =
            if self.is_int_local(evidence) { ev } else { self.builder.ins().sshr_imm(ev, 1) };
        self.builder.ins().iadd_imm(base, i64::from(off))
    }

    /// Reads a data value's constructor tag, borrowing `base`, as an `Int`. For a
    /// niche Scheme-A `Option` the tag is computed from the encoding — `None` is the
    /// immediate `1` (low bit set), `Some` a boxed pointer (low bit clear), so the
    /// tag is `(v & 1) ^ 1` (0 for `None`, 1 for `Some`) — rather than a header read.
    fn data_tag(&mut self, base: &CExpr, niche: Option<NicheKind>, result_ty: &Ty) -> Value {
        let v = self.data_base(base);
        if niche.is_none()
            && let ExprKind::Local(local) = base.kind
            && self.niche_local(local).is_none()
            && let Some(tag) = self.known_tags.get(&local).copied()
        {
            let raw = self.builder.ins().iconst(types::I64, i64::from(tag));
            return if matches!(result_ty, Ty::Con(Con::Int)) {
                self.mark_raw(raw)
            } else {
                self.tag_int(raw)
            };
        }
        if let Some(k) = niche {
            // The tag is 0 for `None`, 1 for `Some`. Scheme A: `None` is the
            // immediate `1` (low bit set), `Some` a boxed pointer (clear), so the tag
            // is `(v & 1) ^ 1`. Scheme B: `None` is the sentinel, so the tag is
            // `v != sentinel`.
            let raw = match k {
                NicheKind::A => {
                    let lowbit = self.builder.ins().band_imm(v, 1);
                    self.builder.ins().bxor_imm(lowbit, 1)
                }
                NicheKind::B => {
                    let sentinel = self.runtime_data_addr("FAI_NONE_VALUE");
                    let is_some = self.builder.ins().icmp(IntCC::NotEqual, v, sentinel);
                    self.builder.ins().uextend(types::I64, is_some)
                }
            };
            let result = if matches!(result_ty, Ty::Con(Con::Int)) {
                self.mark_raw(raw)
            } else {
                let shifted = self.builder.ins().ishl_imm(raw, 1);
                self.builder.ins().bor_imm(shifted, 1)
            };
            if k == NicheKind::A {
                self.tag_bit_values.insert(result, (v, 1, 0));
            }
            return result;
        }
        if self.is_list_value(base) {
            let lowbit = self.builder.ins().band_imm(v, 1);
            let raw = self.builder.ins().bxor_imm(lowbit, 1);
            let result = if matches!(result_ty, Ty::Con(Con::Int)) {
                self.mark_raw(raw)
            } else {
                self.tag_int(raw)
            };
            self.tag_bit_values.insert(result, (v, 1, 0));
            return result;
        }
        if let ExprKind::Local(local) = base.kind
            && let Some(shape) = self.local_data_shape(local)
            && shape.always_boxed
        {
            let raw = match shape.boxed_tag {
                Some(tag) => self.builder.ins().iconst(types::I64, i64::from(tag)),
                None => self.boxed_data_tag(v),
            };
            return if matches!(result_ty, Ty::Con(Con::Int)) {
                self.mark_raw(raw)
            } else {
                self.tag_int(raw)
            };
        }
        if let ExprKind::Local(local) = base.kind
            && let Some(shape) = self.local_data_shape(local)
            && let Some(boxed) = shape.boxed_tag
        {
            let bit = self.builder.ins().band_imm(v, 1);
            let raw = if let Some(immediate) = shape.immediate_tag {
                let delta = i64::from(immediate) - i64::from(boxed);
                let selected = self.builder.ins().imul_imm(bit, delta);
                self.builder.ins().iadd_imm(selected, i64::from(boxed))
            } else {
                let tag = self.builder.ins().iconst(types::I64, i64::from(boxed));
                let immediate = self.untag(v);
                self.builder.ins().select(bit, immediate, tag)
            };
            let result = if matches!(result_ty, Ty::Con(Con::Int)) {
                self.mark_raw(raw)
            } else {
                self.tag_int(raw)
            };
            if let Some(immediate) = shape.immediate_tag {
                self.tag_bit_values.insert(result, (v, boxed, immediate));
            }
            return result;
        }
        let raw = if is_always_boxed_ty(&base.ty) {
            self.boxed_data_tag(v)
        } else {
            let immediate = self.builder.create_block();
            let boxed = self.builder.create_block();
            let done = self.builder.create_block();
            self.builder.append_block_param(done, types::I64);
            let bit = self.builder.ins().band_imm(v, 1);
            self.builder.ins().brif(bit, immediate, &[], boxed, &[]);
            self.builder.switch_to_block(immediate);
            self.builder.seal_block(immediate);
            let tag = self.untag(v);
            self.builder.ins().jump(done, &[tag.into()]);
            self.builder.switch_to_block(boxed);
            self.builder.seal_block(boxed);
            let tag = self.boxed_data_tag(v);
            self.builder.ins().jump(done, &[tag.into()]);
            self.builder.switch_to_block(done);
            self.builder.seal_block(done);
            self.builder.block_params(done)[0]
        };
        // Match desugaring takes a raw tag; an erased consumer retains the
        // uniform immediate representation.
        if matches!(result_ty, Ty::Con(Con::Int)) { self.mark_raw(raw) } else { self.tag_int(raw) }
    }

    /// A nested pattern can introduce an owned alias just to inspect a
    /// constructor tag. The original owner survives this entire sequence.
    /// Keep the alias's layout facts for the tag test, but borrow the word
    /// across the adjacent read instead of incrementing and releasing it.
    fn borrow_tag_alias<'b>(&mut self, e: &'b CExpr) -> Option<&'b CExpr> {
        let ExprKind::Let { local: alias, value, body } = &e.kind else { return None };
        let ExprKind::Dup { local: owner, body: source } = &value.kind else { return None };
        let ExprKind::Let { local, value: tag, body } = &body.kind else { return None };
        let ExprKind::DataTag { base, niche: None } = &tag.kind else { return None };
        let ExprKind::Drop { local: dead, body } = &body.kind else { return None };
        if dead != alias
            || !matches!(source.kind, ExprKind::Local(id) if id == *owner)
            || !matches!(base.kind, ExprKind::Local(id) if id == *alias)
            || [*alias, *owner].iter().any(|&id| {
                self.is_int_local(id) || self.is_f64_local(id) || self.niche_local(id).is_some()
            })
        {
            return None;
        }
        self.bind_let(*alias, source);
        self.bind_let(*local, tag);
        Some(body)
    }

    /// Recognize short, closed ownership sequences before ordinary emission.
    fn ownership_prefix<'b>(&mut self, e: &'b CExpr) -> Option<&'b CExpr> {
        if let Some(body) = self.temporary_decimal(e) {
            return Some(body);
        }
        if let Some(body) = self.borrow_tag_alias(e) {
            return Some(body);
        }
        if !self.concurrent {
            return None;
        }
        // A checked match can only reach Error through its impossible
        // fallthrough. Retain the trap, skipping only adjacent cleanup. Bound
        // lookahead so long chains of ordinary releases stay linear to emit.
        if matches!(e.kind, ExprKind::Drop { .. } | ExprKind::FreeReuse { .. }) {
            let mut tail = e;
            for _ in 0..32 {
                tail = match &tail.kind {
                    ExprKind::Drop { body, .. } | ExprKind::FreeReuse { body, .. } => body,
                    _ => break,
                };
            }
            return matches!(tail.kind, ExprKind::Error).then_some(tail);
        }
        self.take_fields(e)
    }

    /// Fuse a complete run of owned, uniform-slot projections
    /// with the parent release. Concurrent code otherwise calls the runtime
    /// separately for each acquisition and again to drop the parent.
    fn take_fields<'b>(&mut self, e: &'b CExpr) -> Option<&'b CExpr> {
        let ExprKind::Let { value, .. } = &e.kind else { return None };
        let ExprKind::DataField { base, .. } = &crate::take_fields::projection(value).kind else {
            return None;
        };
        let ExprKind::Local(root) = base.kind else { return None };
        let shape = self.local_data_shape(root)?;
        if !(1..=rt::MAX_TRANSFER_FIELDS).contains(&(shape.max_fields as usize))
            || shape.scalars != 0
            || rt::compact_data_metadata(shape.max_tag, shape.max_fields as usize, 0).is_none()
            || self.niche_local(root).is_some()
            || self.borrowed_cursors.contains(&root)
        {
            return None;
        }
        // A valid projection of the highest possible slot proves that this
        // constructor has exactly max_fields, even in a mixed-arity union.
        let mut tail = e;
        let mut bindings = [None; rt::MAX_TRANSFER_FIELDS];
        for index in 0..shape.max_fields {
            let ExprKind::Let { local, value, body } = &tail.kind else { return None };
            let ExprKind::DataField {
                base,
                index: FieldIndex::Const(field),
                scalar: false,
                niche: None,
            } = &crate::take_fields::projection(value).kind
            else {
                return None;
            };
            if !matches!(base.kind, ExprKind::Local(owner) if owner == root)
                || *field != index
                || !self.takeable_fields.contains(&(root, index))
                || self.borrowed_projections.contains(&(root, index))
                || self.niche_local(*local).is_some()
                || self.is_f64_local(*local)
                || matches!(value.ty, Ty::Con(Con::Float) | Ty::Error)
            {
                return None;
            }
            bindings[index as usize] = Some((*local, value.as_ref(), index as usize));
            tail = body;
        }
        // Raw Int reads borrow any full-width box. If no field needs an
        // owner, let the parent release those boxes together instead of
        // transferring them just to drop each one after conversion.
        if bindings
            .iter()
            .flatten()
            .all(|(local, value, _)| self.is_int_local(*local) || is_immediate_ty(&value.ty))
        {
            return None;
        }
        let (token, body) = match &tail.kind {
            ExprKind::Drop { local, body } if *local == root => (None, body),
            ExprKind::Reset { value, token, body } if matches!(value.kind, ExprKind::Local(id) if id == root) => {
                (Some(*token), body)
            }
            _ => return None,
        };
        let cell = self.use_var(root);
        // The words are still borrowed. In particular, unboxing a full-width
        // Int could drop its box while the parent or another field owns it.
        let fields = bindings.map(|binding| {
            binding.map(|(local, value, index)| {
                let field = self.load_slot(cell, rt::COMPACT_FIELDS_OFFSET / 8 + index);
                (local, value, field)
            })
        });
        if let Some(token) = token {
            let reset = self.call1("fai_reset_fields", cell);
            self.define_var(token, reset);
        } else {
            let take = self.runtime("fai_take_fields", 1, false);
            self.builder.ins().call(take, &[cell]);
        }
        // Every field now owns its word, including any integer box. Apply
        // the ordinary local conversion only after the complete transfer.
        for (local, value, field) in fields.into_iter().flatten() {
            self.define_var(local, field);
            self.bce_transfer(local, value);
        }
        Some(body)
    }

    /// Borrows a constant or evidence-indexed physical slot and returns an owned
    /// field. Known uniform slots load and duplicate inline; generic and opaque
    /// slots consult the descriptor and box raw Float bits when necessary.
    fn data_field(
        &mut self,
        base: &CExpr,
        index: FieldIndex,
        scalar: bool,
        niche: Option<NicheKind>,
        result_ty: &Ty,
    ) -> Value {
        if !self.concurrent
            && !scalar
            && niche.is_none()
            && !matches!(
                result_ty,
                Ty::Con(Con::Int | Con::Float | Con::Bool | Con::Char) | Ty::Unit
            )
            && let (ExprKind::Local(root), FieldIndex::Const(field)) = (&base.kind, index)
            && self.takeable_fields.contains(&(*root, field))
            && !self.borrowed_cursors.contains(root)
            && !self.borrowed_projections.contains(&(*root, field))
            && self.niche_local(*root).is_none()
        {
            let cell = self.data_base(base);
            if self.known_scalar_slot(cell, index) == Some(false) {
                let header = self.builder.ins().load(types::I64, MemFlags::trusted(), cell, 0);
                let state = self.builder.ins().band_imm(header, rt::RC_STATE_MASK as i64);
                let unique = self.builder.ins().icmp_imm(IntCC::Equal, state, 1);
                let take = self.builder.create_block();
                let copy = self.builder.create_block();
                let done = self.builder.create_block();
                self.builder.append_block_param(done, types::I64);
                self.builder.ins().brif(unique, take, &[], copy, &[]);
                self.builder.switch_to_block(take);
                self.builder.seal_block(take);
                // The proven continuation only extracts distinct fields before
                // releasing this owner. Move its reference and leave Unit for
                // the existing drop/reset, which must not release it a second time.
                let address = self.field_slot_addr(cell, index);
                let value = self.builder.ins().load(types::I64, MemFlags::trusted(), address, 0);
                let empty = self.builder.ins().iconst(types::I64, 1);
                self.builder.ins().store(MemFlags::trusted(), empty, address, 0);
                self.builder.ins().jump(done, &[value.into()]);
                self.builder.switch_to_block(copy);
                self.builder.seal_block(copy);
                let value = self.data_field_ordinary(base, index, scalar, niche, result_ty);
                self.builder.ins().jump(done, &[value.into()]);
                self.builder.switch_to_block(done);
                self.builder.seal_block(done);
                return self.builder.block_params(done)[0];
            }
        }
        self.data_field_ordinary(base, index, scalar, niche, result_ty)
    }

    fn data_field_ordinary(
        &mut self,
        base: &CExpr,
        index: FieldIndex,
        scalar: bool,
        niche: Option<NicheKind>,
        result_ty: &Ty,
    ) -> Value {
        if niche.is_none()
            && let FieldIndex::Const(index) = index
            && let ExprKind::Local(local) = base.kind
            && self.borrowed_projections.contains(&(local, index))
        {
            let value = self.data_base(base);
            let address = self.field_slot_addr(value, FieldIndex::Const(index));
            return self.builder.ins().load(types::I64, MemFlags::trusted(), address, 0);
        }
        if let Some(k) = niche {
            // A niche `Some` projection: the value *is* the payload, so the
            // projection is the identity (no header load). The result is the payload
            // (standard), not a niche value. A Scheme-B `Int` payload is read raw,
            // borrowing the base (the base's later drop releases any box); every
            // other payload is duplicated (it outlives the base's drop), as the
            // generic field read does.
            let v = self.expr(base);
            if k == NicheKind::B && matches!(result_ty, Ty::Con(Con::Int)) {
                let raw = self.borrow_unbox_int_to_raw(v);
                return self.mark_raw(raw);
            }
            if self.concurrent {
                self.counted_call(v, true, true, Self::call_dup);
                // The payload is a standard word, distinct from its niche alias.
                return self.builder.ins().iadd_imm(v, 0);
            }
            return self.call1("fai_dup", v);
        }
        if scalar || matches!(result_ty, Ty::Con(Con::Float)) {
            return self.float_data_field(base, index);
        }
        if matches!(result_ty, Ty::Con(Con::Int)) {
            return self.int_data_field(base, index);
        }
        let v = self.data_base(base);
        let addr = self.field_slot_addr(v, index);
        let word = self.builder.ins().load(types::I64, MemFlags::trusted(), addr, 0);
        let scalar = self.known_scalar_slot(v, index);
        if scalar == Some(false) || (scalar.is_none() && !field_may_be_float(result_ty)) {
            self.dup_value(word, result_ty);
            return word;
        }
        if scalar == Some(true) {
            return self.call1("fai_box_float", word);
        }
        let idx = match index {
            FieldIndex::Const(n) => self.builder.ins().iconst(types::I64, i64::from(n)),
            FieldIndex::Dyn { base: off, evidence } => self.evidence_slot(off, evidence),
        };
        let compact = self.data_offsets.get(&v).map(|o| *o == rt::COMPACT_FIELDS_OFFSET);
        let is_scalar = data_slot_is_scalar(&mut self.builder, v, idx, compact);
        let boxed = self.builder.create_block();
        let uniform = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.append_block_param(done, types::I64);
        self.builder.ins().brif(is_scalar, boxed, &[], uniform, &[]);
        self.builder.switch_to_block(boxed);
        self.builder.seal_block(boxed);
        let value = self.call1("fai_box_float", word);
        self.builder.ins().jump(done, &[value.into()]);
        self.builder.switch_to_block(uniform);
        self.builder.seal_block(uniform);
        self.dup_value(word, result_ty);
        self.builder.ins().jump(done, &[word.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        self.builder.block_params(done)[0]
    }

    /// A construction-proven scalar flag, independent of the instantiated type.
    fn known_scalar_slot(&self, base: Value, index: FieldIndex) -> Option<bool> {
        match index {
            FieldIndex::Const(i) if i >= 64 => Some(false),
            FieldIndex::Const(i) => {
                self.data_layouts.get(&base).map(|bits| bits & (1u64 << i) != 0)
            }
            FieldIndex::Dyn { .. } => {
                self.data_layouts.get(&base).filter(|bits| **bits == 0).map(|_| false)
            }
        }
    }

    fn is_list_value(&self, value: &CExpr) -> bool {
        is_list_ty(&value.ty)
            || matches!(value.kind, ExprKind::Local(id) if self.var_ty(id).is_some_and(is_list_ty))
    }

    /// List constructors always store uniform head/tail words, including when
    /// their element type is Float. This layout fact survives generic boundaries.
    fn data_base(&mut self, base: &CExpr) -> Value {
        let value = self.expr(base);
        if self.is_list_value(base) {
            self.data_layouts.insert(value, 0);
            self.data_offsets.insert(value, rt::COMPACT_FIELDS_OFFSET);
        } else {
            let ty = match &base.kind {
                ExprKind::Local(id) => self.var_ty(*id).unwrap_or(&base.ty),
                _ => &base.ty,
            };
            let count = match ty {
                Ty::Tuple(fields) => Some(fields.len()),
                Ty::Record(row) if row.tail == RowEnd::Closed => Some(row.fields.len()),
                _ => None,
            };
            if count.is_some_and(|n| (1..=8).contains(&n)) {
                self.data_offsets.insert(value, rt::COMPACT_FIELDS_OFFSET);
            }
        }
        value
    }

    /// The byte address of a field slot within a data cell at `base_v`.
    fn field_slot_addr(&mut self, base_v: Value, index: FieldIndex) -> Value {
        let known = self.data_offsets.get(&base_v).copied();
        let fields = data_fields_base(&mut self.builder, base_v, known);
        match index {
            FieldIndex::Const(n) => self.builder.ins().iadd_imm(fields, i64::from(n) * 8),
            FieldIndex::Dyn { base: off, evidence } => {
                let slot = self.evidence_slot(off, evidence);
                let byte = self.builder.ins().imul_imm(slot, 8);
                self.builder.ins().iadd(fields, byte)
            }
        }
    }

    /// Reads a logical `Float` through its physical scalar-or-boxed slot layout,
    /// borrowing the cell and any field box.
    fn float_data_field(&mut self, base: &CExpr, index: FieldIndex) -> Value {
        let base_v = self.data_base(base);
        self.float_field_value(base_v, index)
    }

    fn float_field_value(&mut self, base: Value, index: FieldIndex) -> Value {
        let known = self.known_scalar_slot(base, index);
        let slot = match index {
            FieldIndex::Const(i) => self.builder.ins().iconst(types::I64, i64::from(i)),
            FieldIndex::Dyn { base: off, evidence } => self.evidence_slot(off, evidence),
        };
        let offset = self.data_offsets.get(&base).copied();
        borrow_float_field(&mut self.builder, base, slot, known, offset)
    }

    /// Reads a monomorphic `Int` field as a raw untagged `i64`: load the field slot
    /// word (a tagged immediate or a boxed-`Int` pointer) and untag/unbox it without
    /// releasing it (a borrow — the cell is dropped later).
    fn int_data_field(&mut self, base: &CExpr, index: FieldIndex) -> Value {
        let base_v = self.data_base(base);
        let addr = self.field_slot_addr(base_v, index);
        let word = self.builder.ins().load(types::I64, MemFlags::trusted(), addr, 0);
        let raw = self.borrow_unbox_int_to_raw(word);
        self.mark_raw(raw)
    }

    /// Emits an immortal static `String` object and yields its address.
    fn string_literal(&mut self, bytes: &[u8]) -> Value {
        let total = rt::STRING_BYTES_OFFSET + bytes.len();
        let mut data = vec![0u8; total];
        data[rt::RC_OFFSET..rt::RC_OFFSET + 8].copy_from_slice(&rt::IMMORTAL_RC.to_le_bytes());
        data[rt::SIZE_OFFSET..rt::SIZE_OFFSET + 8].copy_from_slice(&(total as u64).to_le_bytes());
        data[rt::STRING_LEN_OFFSET..rt::STRING_LEN_OFFSET + 8]
            .copy_from_slice(&(bytes.len() as u64).to_le_bytes());
        data[rt::STRING_BYTES_OFFSET..].copy_from_slice(bytes);

        // Retain the ordinary data section and relocatable descriptor layout.
        // Immortal reference counts are never changed by runtime ownership ops.
        let mut desc = DataDescription::new();
        desc.define(data.into_boxed_slice());
        let descriptor = if bytes.is_ascii() { "FAI_ASCII_STRING_DESC" } else { "FAI_STRING_DESC" };
        let desc_gv = declare_descriptor_in_data(self.module, &mut desc, descriptor);
        desc.write_data_addr(rt::DESC_OFFSET as u32, desc_gv, 0);
        let text = self.define_literal("str", desc);
        self.record_short_text(text, bytes);
        text
    }

    /// A function reference uses its static closure. Each read of a nullary
    /// binding calls its known initializer at that point, even when the result
    /// is itself a function. Its uniform entry takes an empty argument vector
    /// and may return raw Float bits, as for other direct uniform calls.
    fn global_value(&mut self, def: DefId, result_ty: &Ty) -> Value {
        if (self.arity_of)(def) == 0 {
            return self.direct_application(def, &[], result_ty);
        }
        let name = closure_symbol(self.namer, def);
        let data_id =
            self.module.declare_data(&name, Linkage::Import, false, false).expect("declare global");
        self.immortal_address(data_id)
    }

    fn prim(&mut self, op: Prim, args: &[CExpr], result_ty: &Ty) -> Value {
        if op == Prim::IntBox
            && let [arg] = args
        {
            if let ExprKind::DataField { base, index, scalar: false, niche } = &arg.kind {
                let word = if niche.is_some() {
                    self.expr(base)
                } else {
                    let base = self.data_base(base);
                    let address = self.field_slot_addr(base, *index);
                    self.builder.ins().load(types::I64, MemFlags::trusted(), address, 0)
                };
                // The acquired payload has its own representation identity, even
                // when the parent is a wrapper-free Option with identical bits.
                let word = self.builder.ins().iadd_imm(word, 0);
                self.dup_value(word, &Ty::int());
                return word;
            }
            // Identical mask words can share an IntBox binding. Use the
            // same slot conversion as an individual tuple field so that a
            // repeated constant still has a known uniform representation.
            return self.expr_boxed(arg);
        }
        if op == Prim::DataPeek
            && let [base, index] = args
            && let Some(index) = match index.kind {
                ExprKind::Lit(Lit::Int(index)) => u32::try_from(index).ok().map(FieldIndex::Const),
                ExprKind::Local(local) => Some(FieldIndex::Dyn { base: 0, evidence: local }),
                _ => None,
            }
        {
            let base = self.data_base(base);
            let address = self.field_slot_addr(base, index);
            return self.builder.ins().load(types::I64, MemFlags::trusted(), address, 0);
        }
        // Float primitives compile to inline machine `f64` ops when their operands
        // are unboxed; a boxed operand (e.g. inside the uniform mutual-recursion
        // combined function) falls back to the out-of-line runtime float call.
        if let Some(v) = self.float_prim(op, args, result_ty) {
            return v;
        }
        // The hot integer/boolean primitives compile to inline machine code with
        // an immediate fast path; everything else — and the boxed/overflow cases
        // of those — falls through to the out-of-line runtime call below.
        if let Some(v) = self.inline_prim(op, args) {
            return v;
        }
        if let Some(v) = self.slice_prim(op, args) {
            return v;
        }
        // `Array` length/get/set/push on a statically-recognized array operand
        // compile to inline loads/stores (with an inline bounds check + located
        // abort), removing the per-access call + index unbox + dup/drop. A
        // non-array/erased operand falls through to the runtime call below.
        if let Some(v) = self.array_prim(op, args, result_ty) {
            return v;
        }
        if op == Prim::StringBytesAll && op.borrows_operand(&args[0].ty) {
            // Keep the class in scalar registers. A uniform caller may have
            // supplied full-width boxes, which as_raw_int consumes once.
            let mut values = [self.expr_boxed(&args[0]); 5];
            for (slot, arg) in values[1..].iter_mut().zip(&args[1..]) {
                let word = self.expr(arg);
                *slot = self.as_raw_int(word);
            }
            if let Some(table) = self.raw_byte_class(&values[1..]) {
                let f = self.runtime("fai_string_bytes_all_table", 2, true);
                let call = self.builder.ins().call(f, &[values[0], table]);
                return self.builder.inst_results(call)[0];
            }
            let f = self.runtime("fai_string_bytes_all_raw", values.len(), true);
            let call = self.builder.ins().call(f, &values);
            return self.builder.inst_results(call)[0];
        }
        if let Some(v) = self.bytes_prim(op, args) {
            return v;
        }
        // A full-width integer can be formatted directly. At a uniform
        // boundary `as_raw_int` also consumes the argument's integer box.
        if op == Prim::IntToString {
            let n = self.expr(&args[0]);
            let raw = self.as_raw_int(n);
            return self.call1("fai_int_to_string_raw", raw);
        }
        if op == Prim::StrAppendInt {
            let prefix = self.expr_boxed(&args[0]);
            let n = self.expr(&args[1]);
            let raw = self.as_raw_int(n);
            let suffix = self.expr_boxed(&args[2]);
            let append = self.runtime("fai_string_append_int_raw", 3, true);
            let call = self.builder.ins().call(append, &[prefix, raw, suffix]);
            return self.builder.inst_results(call)[0];
        }
        if op == Prim::StringByteAt && matches!(args[0].ty, Ty::Con(Con::String)) {
            return self.string_byte_at(args);
        }
        if op == Prim::StringByteEnd && matches!(args[0].ty, Ty::Con(Con::String)) {
            let text = self.expr_boxed(&args[0]);
            let start = self.expr(&args[1]);
            let start = self.as_raw_int(start);
            let byte = self.expr(&args[2]);
            let byte = self.as_raw_int(byte);
            let f = self.runtime("fai_string_byte_end_raw", 3, true);
            let call = self.builder.ins().call(f, &[text, start, byte]);
            let offset = self.builder.inst_results(call)[0];
            return self.mark_raw(offset);
        }
        if op == Prim::StrConcat
            && let Some(value) = self.append_literal(args)
        {
            return value;
        }
        // A float operand of a non-float primitive (e.g. `{ r with x = … }`'s new
        // value) crosses a uniform `i64` boundary, so it is boxed in.
        let vals: Vec<Value> = args.iter().map(|a| self.expr_boxed(a)).collect();
        if self.concurrent
            && op == Prim::TextPairsFromList
            && let [source] = vals.as_slice()
            && let Some(table) = self.literal_text_pairs(*source)
        {
            return table;
        }
        // An inspect-only primitive whose operands reference counting lent (boxed,
        // reference-counted values) calls the non-consuming runtime variant — the
        // caller drops them at their last use. Reference counting selects the
        // same variant and follows its per-argument contract; borrowed byte/text
        // readers still consume their scalar indices.
        let symbol = match op.borrowed_runtime_symbol() {
            Some(borrowed) if args.first().is_some_and(|a| op.borrows_operand(&a.ty)) => borrowed,
            _ => op.runtime_symbol(),
        };
        // Every primitive (including `Console.writeLine`, which yields Unit)
        // returns a value.
        let f = self.runtime(symbol, op.arity(), true);
        let call = self.builder.ins().call(f, &vals);
        let result = self.builder.inst_results(call)[0];
        // Float consumers use F64 machine values. An Int result remains a tagged
        // runtime word until its consumer converts it at a binding, merge, or
        // ABI boundary; its lack of a raw-int marker records that distinction.
        if matches!(result_ty, Ty::Con(Con::Float)) && !self.is_f64(result) {
            self.owning_unbox(result)
        } else {
            result
        }
    }

    /// Immutable byte readers keep scalar indices and offsets in raw registers.
    /// Length and indexing are inline. The search routines borrow their buffers
    /// throughout the operation, including in concurrent code.
    fn bytes_prim(&mut self, op: Prim, args: &[CExpr]) -> Option<Value> {
        if !matches!(&args.first()?.ty, Ty::Con(Con::Bytes)) {
            return None;
        }
        let search = match op {
            Prim::BytesFind => Some("fai_bytes_find_raw"),
            Prim::BytesFindUtf8 => Some("fai_bytes_find_utf8_raw"),
            Prim::BytesSpan => Some("fai_bytes_span_raw"),
            Prim::BytesLength | Prim::BytesGet => None,
            _ => return None,
        };
        if let Some(symbol) = search {
            // The two borrowed operands are in different positions for a
            // span and a search. Scalar bounds are owned: converting a
            // uniform one to raw also releases any full-width integer box.
            let mut values: [Value; 4] = std::array::from_fn(|i| {
                let value = self.expr(&args[i]);
                if op.borrows_argument(i, &args[0].ty) {
                    self.ensure_boxed(value)
                } else {
                    self.as_raw_int(value)
                }
            });
            let symbol = if op == Prim::BytesSpan
                && let Some(table) = self.boxed_byte_class(values[3])
            {
                values[3] = table;
                "fai_bytes_span_table"
            } else {
                symbol
            };
            let function = self.runtime(symbol, values.len(), true);
            let call = self.builder.ins().call(function, &values);
            return Some(self.mark_raw(self.builder.inst_results(call)[0]));
        }
        let base = self.expr(&args[0]);
        let offset = i32::try_from(rt::STRING_LEN_OFFSET).expect("byte length offset");
        if op == Prim::BytesLength {
            let length = self.builder.ins().load(types::I64, MemFlags::trusted(), base, offset);
            return Some(self.mark_raw(length));
        }

        let index = self.expr(&args[1]);
        // The buffer is borrowed, but its scalar index is an owned argument. A
        // uniform full-width index must release its box after reading the word.
        let index = self.as_raw_int(index);
        let length = self.builder.ins().load(types::I64, MemFlags::trusted(), base, offset);
        let in_bounds = self.builder.ins().icmp(IntCC::UnsignedLessThan, index, length);
        let valid = self.builder.create_block();
        let invalid = self.builder.create_block();
        self.builder.set_cold_block(invalid);
        self.builder.ins().brif(in_bounds, valid, &[], invalid, &[]);

        self.builder.switch_to_block(invalid);
        self.builder.seal_block(invalid);
        self.runtime_fault("fai_bytes_index_panic", &[], false);

        self.builder.switch_to_block(valid);
        self.builder.seal_block(valid);
        let address = self.builder.ins().iadd(base, index);
        let offset = i32::try_from(rt::STRING_BYTES_OFFSET).expect("byte payload offset");
        let byte = self.builder.ins().uload8(types::I64, MemFlags::trusted(), address, offset);
        Some(self.mark_raw(byte))
    }

    /// Resolve the inline base before adding the shared byte-payload offset.
    /// Views always retain an inline base, so this needs at most one indirection.
    fn string_window(&mut self, text: Value) -> Value {
        let descriptor = self.load_slot(text, rt::DESC_OFFSET / 8);
        let kind = self.load_slot(descriptor, 0);
        let view = self.builder.ins().icmp_imm(IntCC::Equal, kind, rt::KIND_STRING_SLICE as i64);
        let slice = self.builder.create_block();
        let ready = self.builder.create_block();
        let base = self.builder.append_block_param(ready, types::I64);
        self.builder.ins().brif(view, slice, &[], ready, &[text.into()]);
        self.builder.switch_to_block(slice);
        self.builder.seal_block(slice);
        let owner = self.builder.ins().load(
            types::I64,
            MemFlags::new(),
            text,
            rt::SLICE_BASE_OFFSET as i32,
        );
        let offset = self.builder.ins().load(
            types::I64,
            MemFlags::new(),
            text,
            rt::SLICE_OFFSET_OFFSET as i32,
        );
        let window = self.builder.ins().iadd(owner, offset);
        self.builder.ins().jump(ready, &[window.into()]);
        self.builder.switch_to_block(ready);
        self.builder.seal_block(ready);
        base
    }

    /// Byte-based standard-library parsers can read text without converting
    /// it to a separate Bytes value. A negative index fails the unsigned test.
    fn string_byte_at(&mut self, args: &[CExpr]) -> Value {
        let text = self.expr_boxed(&args[0]);
        let index = self.expr(&args[1]);
        let index = self.as_raw_int(index);
        let length = self.load_slot(text, rt::STRING_LEN_OFFSET / 8);
        let valid = self.builder.ins().icmp(IntCC::UnsignedLessThan, index, length);
        let read = self.builder.create_block();
        let done = self.builder.create_block();
        let result = self.builder.append_block_param(done, types::I64);
        let missing = self.builder.ins().iconst(types::I64, -1);
        self.builder.ins().brif(valid, read, &[], done, &[missing.into()]);
        self.builder.switch_to_block(read);
        self.builder.seal_block(read);
        let base = self.string_window(text);
        let address = self.builder.ins().iadd(base, index);
        let byte = self.builder.ins().uload8(
            types::I64,
            MemFlags::new(),
            address,
            rt::STRING_BYTES_OFFSET as i32,
        );
        self.builder.ins().jump(done, &[byte.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        self.mark_raw(result)
    }

    /// Slices consume their scalar bounds. Decode a uniform index once, including
    /// its drop, or use an existing raw Int. A byte slice can borrow or consume
    /// its input according to the ownership chosen at the call.
    fn slice_prim(&mut self, op: Prim, args: &[CExpr]) -> Option<Value> {
        let symbol = match op {
            Prim::BytesSlice => "fai_bytes_slice_raw_borrowed",
            Prim::BytesSliceOwned => "fai_bytes_slice_raw",
            Prim::StringSubstring => "fai_string_substring_raw",
            Prim::StringTake => "fai_string_take_raw",
            Prim::StringDrop => "fai_string_drop_raw",
            _ => return None,
        };
        let first = self.expr(&args[0]);
        let mut words = [self.as_raw_int(first); 3];
        if args.len() == 3 {
            let second = self.expr(&args[1]);
            words[1] = self.as_raw_int(second);
        }
        words[args.len() - 1] = self.expr_boxed(&args[args.len() - 1]);
        let function = self.runtime(symbol, args.len(), true);
        let call = self.builder.ins().call(function, &words[..args.len()]);
        Some(self.builder.inst_results(call)[0])
    }

    /// Appends a short literal directly into a unique inline String with room.
    /// Shared buffers, slice views, growth, and concurrent programs keep the
    /// runtime path. The literal is immortal, so the fast path owes it no drop.
    fn append_literal(&mut self, args: &[CExpr]) -> Option<Value> {
        if self.concurrent || args.len() != 2 {
            return None;
        }
        let ExprKind::Lit(Lit::Str(bytes)) = &args[1].kind else { return None };
        if bytes.len() > crate::string_loop::MAX_LITERAL_BYTES {
            return None;
        }
        let left = self.expr_boxed(&args[0]);
        if bytes.is_empty() {
            return Some(left);
        }
        let owned_inline = if matches!(args[0].kind, ExprKind::Local(local) if self.unique_string_locals.contains(&local))
        {
            None
        } else {
            let rc = self.builder.ins().load(
                types::I64,
                MemFlags::trusted(),
                left,
                rt::RC_OFFSET as i32,
            );
            let unique = self.builder.ins().icmp_imm(IntCC::Equal, rc, 1);
            let desc = self.builder.ins().load(
                types::I64,
                MemFlags::trusted(),
                left,
                rt::DESC_OFFSET as i32,
            );
            let inline = self.inline_string_descriptor(desc);
            Some(self.builder.ins().band(unique, inline))
        };
        let len = self.builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            left,
            rt::STRING_LEN_OFFSET as i32,
        );
        let size =
            self.builder.ins().load(types::I64, MemFlags::trusted(), left, rt::SIZE_OFFSET as i32);
        let capacity = self.builder.ins().iadd_imm(size, -(rt::STRING_BYTES_OFFSET as i64));
        // Valid String lengths are bounded by the signed allocation limit, so
        // adding at most sixteen cannot wrap the unsigned machine word.
        let need = self.builder.ins().iadd_imm(len, bytes.len() as i64);
        let room = self.builder.ins().icmp(IntCC::UnsignedLessThanOrEqual, need, capacity);
        let fast = match owned_inline {
            Some(owned_inline) => self.builder.ins().band(owned_inline, room),
            None => room,
        };
        let fast_b = self.builder.create_block();
        let slow_b = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.append_block_param(done, types::I64);
        self.builder.ins().brif(fast, fast_b, &[], slow_b, &[]);

        self.builder.switch_to_block(fast_b);
        self.builder.seal_block(fast_b);
        let destination = self.builder.ins().iadd(left, len);
        let mut offset = 0;
        for width in [8, 4, 2, 1] {
            while bytes.len() - offset >= width {
                let (ty, word) = literals::word(&bytes[offset..offset + width]);
                let value = self.builder.ins().iconst(ty, word);
                self.builder.ins().store(
                    MemFlags::new().with_notrap(),
                    value,
                    destination,
                    (rt::STRING_BYTES_OFFSET + offset) as i32,
                );
                offset += width;
            }
        }
        self.store_field(left, rt::STRING_LEN_OFFSET, need);
        if !bytes.is_ascii() {
            let descriptor = self.runtime_data_addr("FAI_STRING_DESC");
            self.store_field(left, rt::DESC_OFFSET, descriptor);
        }
        self.builder.ins().jump(done, &[left.into()]);

        self.builder.switch_to_block(slow_b);
        self.builder.seal_block(slow_b);
        let right = self.string_literal(bytes);
        let value = self.prim_runtime_call(Prim::StrConcat, &[left, right]);
        self.builder.ins().jump(done, &[value.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        Some(self.builder.block_params(done)[0])
    }

    fn inline_string_descriptor(&mut self, descriptor: Value) -> Value {
        let ordinary = self.runtime_data_addr("FAI_STRING_DESC");
        let ascii = self.runtime_data_addr("FAI_ASCII_STRING_DESC");
        let is_ordinary = self.builder.ins().icmp(IntCC::Equal, descriptor, ordinary);
        let is_ascii = self.builder.ins().icmp(IntCC::Equal, descriptor, ascii);
        self.builder.ins().bor(is_ordinary, is_ascii)
    }

    /// A saturated foreign (native) call.
    ///
    /// A **raw** foreign (a built-in host capability) boxes each operand into the
    /// uniform value ABI and calls the symbol out-of-line — the same generic path a
    /// non-inline primitive uses (a scalar `Float` result is unboxed; an `Int`
    /// remains tagged until its consumer requires a raw value).
    ///
    /// A **marshalled** foreign (a user `foreign`) converts each operand and the
    /// result between the Fai value and a plain native type (see
    /// [`Self::marshalled_foreign`]).
    fn foreign(&mut self, symbol: &str, args: &[CExpr], marshalled: bool, result_ty: &Ty) -> Value {
        if marshalled {
            return self.marshalled_foreign(symbol, args, result_ty);
        }
        let vals: Vec<Value> = args.iter().map(|a| self.expr_boxed(a)).collect();
        let f = self.runtime(symbol, vals.len(), true);
        let call = self.builder.ins().call(f, &vals);
        let result = self.builder.inst_results(call)[0];
        if matches!(result_ty, Ty::Con(Con::Float)) && !self.is_f64(result) {
            self.owning_unbox(result)
        } else {
            result
        }
    }

    /// A reference to a runtime/foreign function with an explicit native signature
    /// (Cranelift types), for the marshalled-ABI calls whose parameters/result are
    /// not all uniform `i64` (an `f64` `Float`, or a `void`-returning `Unit`).
    /// Imports are deduplicated by name in the module, so this need not cache.
    fn runtime_typed(
        &mut self,
        name: &str,
        params: &[types::Type],
        ret: Option<types::Type>,
    ) -> FuncRef {
        let mut sig = self.module.make_signature();
        for &t in params {
            sig.params.push(AbiParam::new(t));
        }
        if let Some(t) = ret {
            sig.returns.push(AbiParam::new(t));
        }
        let id = self
            .module
            .declare_function(name, Linkage::Import, &sig)
            .expect("declare typed runtime function");
        self.module.declare_func_in_func(id, self.builder.func)
    }

    /// Calls a runtime function with an explicit native signature, returning its
    /// single result value.
    fn typed_call(
        &mut self,
        name: &str,
        params: &[types::Type],
        ret: types::Type,
        args: &[Value],
    ) -> Value {
        self.unique_float_cells.clear();
        let f = self.runtime_typed(name, params, Some(ret));
        let call = self.builder.ins().call(f, args);
        self.builder.inst_results(call)[0]
    }

    /// A saturated **marshalled** foreign call (a user `foreign`): each operand is
    /// converted from its Fai value to a plain native value (`Int`/`Bool` → `i64`,
    /// `Float` → `f64`, `String` → a borrowed `(ptr, len)` pair), the native symbol
    /// is called with the derived C-style signature, and the result is converted
    /// back. Operands are then dropped (consumed) — a `String` is borrowed only for
    /// the duration of the call. A `String` result is returned through a trailing
    /// out-length pointer (`const char* f(…, int64_t* out_len)`), copied into a
    /// fresh Fai `String`. The signature's types are guaranteed marshallable by the
    /// `FAI7003` check, so an unexpected type here is a compiler invariant.
    fn marshalled_foreign(&mut self, symbol: &str, args: &[CExpr], result_ty: &Ty) -> Value {
        // Evaluate operands to uniform Fai values (the marshal-in helpers take a
        // boxed value); keep them to drop after the call.
        let arg_vals: Vec<(Value, Ty)> =
            args.iter().map(|a| (self.expr_boxed(a), a.ty.clone())).collect();

        let mut native_args: Vec<Value> = Vec::new();
        let mut param_types: Vec<types::Type> = Vec::new();
        for (v, ty) in &arg_vals {
            match ty {
                Ty::Con(Con::Int) => {
                    native_args.push(self.typed_call(
                        "fai_marshal_int",
                        &[types::I64],
                        types::I64,
                        &[*v],
                    ));
                    param_types.push(types::I64);
                }
                Ty::Con(Con::Bool) => {
                    native_args.push(self.typed_call(
                        "fai_marshal_bool",
                        &[types::I64],
                        types::I64,
                        &[*v],
                    ));
                    param_types.push(types::I64);
                }
                Ty::Con(Con::Float) => {
                    native_args.push(self.typed_call(
                        "fai_marshal_float",
                        &[types::I64],
                        types::F64,
                        &[*v],
                    ));
                    param_types.push(types::F64);
                }
                Ty::Con(Con::String) => {
                    let ptr =
                        self.typed_call("fai_marshal_string_ptr", &[types::I64], types::I64, &[*v]);
                    let len =
                        self.typed_call("fai_marshal_string_len", &[types::I64], types::I64, &[*v]);
                    native_args.push(ptr);
                    param_types.push(types::I64);
                    native_args.push(len);
                    param_types.push(types::I64);
                }
                // `Unit` is the empty value: it contributes no native argument (the
                // native function is nullary in that position). The Fai value is
                // still dropped below (a no-op for the immediate).
                Ty::Unit => {}
                // Everything else is rejected by FAI5003 before codegen; keep this
                // total for an (already-reported) bad signature.
                _ => {}
            }
        }

        // A `String` result is returned via a trailing out-length pointer.
        let out_len_slot = if matches!(result_ty, Ty::Con(Con::String)) {
            let slot = self.builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                8,
                3,
            ));
            let addr = self.builder.ins().stack_addr(types::I64, slot, 0);
            native_args.push(addr);
            param_types.push(types::I64);
            Some(slot)
        } else {
            None
        };

        let ret_type = match result_ty {
            Ty::Con(Con::Float) => Some(types::F64),
            Ty::Unit => None,
            _ => Some(types::I64),
        };

        let f = self.runtime_typed(symbol, &param_types, ret_type);
        let call = self.builder.ins().call(f, &native_args);
        let native_result = ret_type.map(|_| self.builder.inst_results(call)[0]);

        // Copy a native string result before releasing any input: it may be a
        // view of the borrowed input buffer, valid until those operands die.
        let result = match result_ty {
            Ty::Con(Con::Int) => self.call1("fai_box_int", native_result.unwrap()),
            Ty::Con(Con::Bool) => self.call1("fai_marshal_bool_result", native_result.unwrap()),
            // The native result is already an unboxed `f64`; return it as such (the
            // surrounding codegen boxes it where it crosses a uniform slot), mirroring
            // a scalar-`Float` value from any other producer.
            Ty::Con(Con::Float) => native_result.unwrap(),
            Ty::Con(Con::String) => {
                let ptr = native_result.unwrap();
                let len = self.builder.ins().stack_load(types::I64, out_len_slot.unwrap(), 0);
                self.typed_call(
                    "fai_marshal_string_result",
                    &[types::I64, types::I64],
                    types::I64,
                    &[ptr, len],
                )
            }
            _ => self.builder.ins().iconst(types::I64, rt::FAI_UNIT),
        };
        for (v, _) in &arg_vals {
            self.call_drop(*v);
        }
        result
    }

    /// Applies a binding `local = value` to the bounds-check-elimination fact
    /// graph: a saturated direct call threads the callee's result facts; everything
    /// else (arithmetic, lengths, comparisons, projections, literals) is handled by
    /// the value-shape transfer.
    fn bce_transfer(&mut self, local: LocalId, value: &CExpr) {
        // Peel any reference-count wrappers the rc pass inserted around the value.
        let inner = fai_core::bounds::peel_rc(value);
        if let ExprKind::DataTag { base, niche: None } = &inner.kind
            && let ExprKind::Local(root) = base.kind
            && self.niche_local(root).is_none()
        {
            self.tag_sources.insert(local, root);
        } else if let ExprKind::Local(source) = inner.kind
            && let Some(root) = self.tag_sources.get(&source).copied()
        {
            self.tag_sources.insert(local, root);
        }
        if let Some(test) = self.tag_test(inner) {
            self.tag_tests.insert(local, test);
        }
        if let ExprKind::App { func, args, .. } = &inner.kind
            && let ExprKind::Global(d) = &func.kind
        {
            let sig = (self.result_facts_of)(*d);
            if !sig.is_empty() {
                self.bounds.transfer_call(local, &sig, args);
                return;
            }
        }
        self.bounds.transfer_let(local, value);
    }

    fn tag_test(&self, e: &CExpr) -> Option<(LocalId, u32)> {
        match &e.kind {
            ExprKind::Local(local) => self.tag_tests.get(local).copied(),
            ExprKind::Prim { op: Prim::Eq, args } => {
                let [left, right] = args.as_slice() else { return None };
                let (ExprKind::Local(tag), ExprKind::Lit(Lit::Int(value))) =
                    (&left.kind, &right.kind)
                else {
                    return None;
                };
                Some((*self.tag_sources.get(tag)?, u32::try_from(*value).ok()?))
            }
            _ => None,
        }
    }

    fn refine_tag(&mut self, cond: &CExpr, yes: bool) {
        if let Some((root, tag)) = self.tag_test(cond) {
            if yes {
                self.known_tags.insert(root, tag);
            } else if tag <= 1
                && self.local_data_shape(root).is_some_and(|shape| {
                    matches!(
                        (shape.boxed_tag, shape.immediate_tag),
                        (Some(0), Some(1)) | (Some(1), Some(0))
                    )
                })
            {
                self.known_tags.insert(root, 1 - tag);
            }
        }
    }

    /// Compiles an `Array` length/get/set/push whose operand is a statically
    /// recognized array (`App(Con::Array, elem)`) to inline loads/stores, returning
    /// `None` for any other primitive or an unrecognized operand type (a bare
    /// `Ty::Error`, a non-array prim) — which then takes the runtime call. The
    /// element type drives only the get result representation and the set
    /// old-element release; length/push are element-type agnostic. A type-variable
    /// or erased (`App(Con::Array, Error)`, the combined mutual-recursion function)
    /// element takes the uniform path, so concrete *and* generic sites inline.
    fn array_prim(&mut self, op: Prim, args: &[CExpr], result_ty: &Ty) -> Option<Value> {
        // A task may migrate at suspension. Reads and writes within existing
        // capacity need no cached worker-local pool address. Scheduled writes
        // check ownership atomically; all allocation stays in the runtime.
        if self.concurrent
            && !matches!(
                op,
                Prim::ArrayLength
                    | Prim::ArrayGet
                    | Prim::ArrayPeek
                    | Prim::ArraySet
                    | Prim::ArrayPush
                    | Prim::ArrayPushReserved
            )
        {
            return None;
        }
        // `Array.withCapacity` (and `empty`/`singleton`/the builders that bottom out
        // in it) inlines the pooled allocation fast path regardless of element type
        // — an array's slots are uniform words — so it is handled before the
        // array-operand gate below: its operand is the capacity `Int`, not an array.
        if op == Prim::ArrayWithCapacity {
            return Some(self.array_with_capacity_inline(args));
        }
        // Gate on the operand being a recognizable array. Only the head survives the
        // object-cache wire form (an `App`'s argument is projected away, so a cached
        // `Array Float` operand reconstructs as `App(Array, Error)`); the *element*
        // representation is therefore read from a wire-preserved standalone type —
        // the get's result type and the set's value-argument type — never the
        // operand's (possibly erased) element.
        array_elem(&args[0].ty)?;
        match op {
            Prim::ArrayLength => Some(self.array_length_inline(args)),
            Prim::ArrayGet => Some(self.array_get_inline(args, result_ty, false)),
            Prim::ArrayPeek => Some(self.array_get_inline(args, result_ty, true)),
            Prim::ArraySet => Some(self.array_set_inline(args)),
            Prim::ArrayUnique => Some(self.array_unique_inline(args)),
            Prim::ArrayTake => Some(self.array_take_inline(args, result_ty)),
            Prim::ArrayPut => Some(self.array_put_inline(args)),
            Prim::ArrayPushReserved if !self.concurrent => {
                Some(self.array_push_reserved_inline(args))
            }
            Prim::ArrayPush | Prim::ArrayPushReserved => Some(self.array_push_inline(args)),
            _ => None,
        }
    }

    /// Inlines the pooled allocation fast path for an `Array` buffer of `size`
    /// bytes, returning the new cell with its header written (rc = 1, the array
    /// descriptor, the size) but its length field **left unset** for the caller. If
    /// `size`'s class is pooled and its thread-local free list is non-empty, the
    /// recycled cell is popped inline (load the head, store the next-free pointer
    /// back) and the header written inline; otherwise the runtime `fai_alloc_array`
    /// fallback allocates it (system allocator / pool miss). `size` is a raw `i64`
    /// (a byte count), and `self.pool_heads_base` is set (the body pre-scan found
    /// the allocation). Mirrors `alloc_obj`'s pooled path.
    fn inline_alloc_array(&mut self, size: Value) -> Value {
        let base = self.pool_heads_base.expect("pool heads base for an inlined array allocation");
        let max_pooled = i64::try_from(rt::MAX_POOLED_SIZE).expect("max pooled size");

        // Pooled iff `0 < size <= MAX_POOLED_SIZE`; an array size is always at least
        // the element-base offset (> 0), so an unsigned `<=` is the whole gate. The
        // class head slot sits at `base + size` (class * SIZE_STEP == size).
        let pooled = self.builder.ins().icmp_imm(IntCC::UnsignedLessThanOrEqual, size, max_pooled);
        let slot = self.builder.ins().iadd(base, size);

        let pooled_b = self.builder.create_block();
        let fast_b = self.builder.create_block();
        let slow_b = self.builder.create_block();
        let merge_b = self.builder.create_block();
        self.builder.append_block_param(merge_b, types::I64);
        self.builder.ins().brif(pooled, pooled_b, &[], slow_b, &[]);

        // Pooled size: take the free list's head if non-empty, else the runtime.
        self.builder.switch_to_block(pooled_b);
        self.builder.seal_block(pooled_b);
        let head = self.builder.ins().load(types::I64, MemFlags::trusted(), slot, 0);
        let hit = self.builder.ins().icmp_imm(IntCC::NotEqual, head, 0);
        self.builder.ins().brif(hit, fast_b, &[], slow_b, &[]);

        // Fast path: pop (store the cell's next-free pointer back as the new head)
        // and write the object header inline.
        self.builder.switch_to_block(fast_b);
        self.builder.seal_block(fast_b);
        let next = self.builder.ins().load(types::I64, MemFlags::trusted(), head, 0);
        self.builder.ins().store(MemFlags::trusted(), next, slot, 0);
        let one = self.builder.ins().iconst(types::I64, 1);
        self.store_field(head, rt::RC_OFFSET, one);
        let desc = self.runtime_data_addr("FAI_ARRAY_DESC");
        self.store_field(head, rt::DESC_OFFSET, desc);
        self.store_field(head, rt::SIZE_OFFSET, size);
        self.note_inline_alloc(size);
        self.builder.ins().jump(merge_b, &[head.into()]);

        // Slow path: the runtime allocator (unpooled size, or an empty free list).
        self.builder.switch_to_block(slow_b);
        self.builder.seal_block(slow_b);
        let f = self.runtime("fai_alloc_array", 1, true);
        let call = self.builder.ins().call(f, &[size]);
        let allocated = self.builder.inst_results(call)[0];
        self.builder.ins().jump(merge_b, &[allocated.into()]);

        self.builder.switch_to_block(merge_b);
        self.builder.seal_block(merge_b);
        self.builder.block_params(merge_b)[0]
    }

    /// Inlines the pooled free path for an `Array` buffer `p` of `size` bytes whose
    /// reference-counted children have already been moved out (the push-grow case),
    /// so it is reclaimed without a child scan. If `size`'s class is pooled the cell
    /// is pushed back onto its free list inline (store the old head into the cell's
    /// first word, make the cell the new head); otherwise the runtime `fai_free`
    /// reclaims it. Mirrors `free_obj`'s pooled path.
    fn inline_free_array(&mut self, p: Value, size: Value) {
        let base = self.pool_heads_base.expect("pool heads base for an inlined array free");
        let max_pooled = i64::try_from(rt::MAX_POOLED_SIZE).expect("max pooled size");

        let pooled = self.builder.ins().icmp_imm(IntCC::UnsignedLessThanOrEqual, size, max_pooled);
        let slot = self.builder.ins().iadd(base, size);

        let fast_b = self.builder.create_block();
        let slow_b = self.builder.create_block();
        let merge_b = self.builder.create_block();
        self.builder.ins().brif(pooled, fast_b, &[], slow_b, &[]);

        // Fast path: push the cell onto its class's free list (intrusive next-pointer
        // in the cell's first word).
        self.builder.switch_to_block(fast_b);
        self.builder.seal_block(fast_b);
        let head = self.builder.ins().load(types::I64, MemFlags::trusted(), slot, 0);
        self.builder.ins().store(MemFlags::trusted(), head, p, 0);
        self.builder.ins().store(MemFlags::trusted(), p, slot, 0);
        self.note_inline_free(size);
        self.builder.ins().jump(merge_b, &[]);

        // Slow path: the runtime reclaims an unpooled (large) buffer.
        self.builder.switch_to_block(slow_b);
        self.builder.seal_block(slow_b);
        let f = self.runtime("fai_free", 1, false);
        self.builder.ins().call(f, &[p]);
        self.builder.ins().jump(merge_b, &[]);

        self.builder.switch_to_block(merge_b);
        self.builder.seal_block(merge_b);
    }

    /// Records, in a debug build, one heap allocation the inlined fast path made
    /// without calling the runtime allocator, keeping the live-object and
    /// cumulative-allocation counters balanced with the eventual release. Emitted
    /// only under `debug_assertions` (the runtime counters exist only there, and the
    /// compiler and runtime build under one profile), so a release build's fast path
    /// stays call-free.
    fn note_inline_alloc(&mut self, size: Value) {
        if crate::INSTRUMENT_ALLOCATIONS {
            let f = self.runtime("fai_note_alloc", 1, false);
            self.builder.ins().call(f, &[size]);
        }
    }

    /// Records, in a debug build, one heap free the inlined fast path made without
    /// calling the runtime (the counter peer of [`note_inline_alloc`]).
    fn note_inline_free(&mut self, size: Value) {
        if crate::INSTRUMENT_ALLOCATIONS {
            let f = self.runtime("fai_note_free", 1, false);
            self.builder.ins().call(f, &[size]);
        }
    }

    /// `Array.withCapacity`: inline the pooled allocation of an empty array with
    /// room for `cap` elements. The capacity is clamped to non-negative (matching
    /// the runtime's `max(0)`), the byte size derived as `ARRAY_ELEMS_OFFSET +
    /// cap * 8`, the buffer popped from the free list (or the runtime fallback), and
    /// the length initialized to 0. A constant capacity folds the gate and size to
    /// constants. The capacity operand is consumed, including a boxed `Int`.
    fn array_with_capacity_inline(&mut self, args: &[CExpr]) -> Value {
        let cap = self.expr(&args[0]);
        let cap = self.as_raw_int(cap);
        // Clamp to non-negative: a negative capacity becomes 0 (an empty buffer),
        // so the derived size is always a valid pooled-or-large array size.
        let zero = self.builder.ins().iconst(types::I64, 0);
        let cap = self.builder.ins().smax(cap, zero);
        self.check_array_capacity(cap);
        let elems_off = i64::from(u32::try_from(rt::ARRAY_ELEMS_OFFSET).expect("array elems off"));
        let bytes = self.builder.ins().ishl_imm(cap, 3);
        let size = self.builder.ins().iadd_imm(bytes, elems_off);
        let arr = self.inline_alloc_array(size);
        // A fresh array starts empty (length 0).
        self.store_field(arr, rt::ARRAY_LEN_OFFSET, zero);
        arr
    }

    /// Rejects a capacity before its element-byte multiplication can wrap or
    /// exceed the allocator's signed pointer-offset limit.
    fn check_array_capacity(&mut self, cap: Value) {
        let max = i64::try_from(rt::MAX_ARRAY_CAPACITY).expect("maximum array capacity");
        let fits = self.builder.ins().icmp_imm(IntCC::UnsignedLessThanOrEqual, cap, max);
        let valid = self.builder.create_block();
        let invalid = self.builder.create_block();
        self.builder.ins().brif(fits, valid, &[], invalid, &[]);
        self.builder.switch_to_block(invalid);
        self.builder.seal_block(invalid);
        self.runtime_fault("fai_allocation_size_panic", &[], false);
        self.builder.switch_to_block(valid);
        self.builder.seal_block(valid);
    }

    /// `Array.length`: an inline load of the length field as a raw `Int`. The array
    /// is borrowed (length read without consuming), so nothing is dropped.
    fn array_length_inline(&mut self, args: &[CExpr]) -> Value {
        let base = self.expr(&args[0]);
        let off = i32::try_from(rt::ARRAY_LEN_OFFSET).expect("array length offset");
        let flags = self.array_length_flags(&args[0]);
        let len = self.builder.ins().load(types::I64, flags, base, off);
        self.mark_raw(len)
    }

    fn array_length_flags(&self, array: &CExpr) -> MemFlags {
        let flags = MemFlags::trusted();
        if matches!(array.kind, ExprKind::Local(local) if self.borrowed_array_params.contains(&local))
        {
            flags.with_readonly()
        } else {
            flags
        }
    }

    /// Reads the index operand as a raw `i64` without consuming it (matching the
    /// runtime's non-consuming `unbox_int`): a raw value passes through, a tagged
    /// immediate is untagged, a boxed `Int` is read (not released).
    fn array_index_raw(&mut self, idx: &CExpr) -> Value {
        let v = self.expr(idx);
        if self.is_raw_int(v) { v } else { self.borrow_unbox_int_to_raw(v) }
    }

    /// The byte address of element `raw_idx` in array `base`
    /// (`base + ARRAY_ELEMS_OFFSET + raw_idx * 8`), returned with the constant
    /// `ARRAY_ELEMS_OFFSET` to fold into the load/store instruction.
    fn array_elem_addr(&mut self, base: Value, raw_idx: Value) -> (Value, i32) {
        let elem_off = self.builder.ins().ishl_imm(raw_idx, 3);
        let addr = self.builder.ins().iadd(base, elem_off);
        let slot_off = i32::try_from(rt::ARRAY_ELEMS_OFFSET).expect("array elems offset");
        (addr, slot_off)
    }

    /// Tests at runtime whether array `base` stores raw, unboxed `f64` elements
    /// (it carries the float-array descriptor) — the self-tag a float `push`
    /// applied. The descriptor word (offset 8) shares the header cache line the
    /// access already touches, so this is a hot load + compare. Used only on the
    /// generic (type-variable element) path, where the static type cannot say.
    fn array_is_float(&mut self, base: Value) -> Value {
        let desc_off = i32::try_from(rt::DESC_OFFSET).expect("desc offset");
        let desc = self.builder.ins().load(types::I64, MemFlags::trusted(), base, desc_off);
        let float_desc = self.runtime_data_addr("FAI_FLOAT_ARRAY_DESC");
        self.builder.ins().icmp(IntCC::Equal, desc, float_desc)
    }

    /// The float self-tag for a generic array access on `base`: a precomputed
    /// loop-invariant tag when `base` is a cached array value (see
    /// [`Self::array_float_tag`]), reused instead of reloading the descriptor, or a
    /// fresh inline [`Self::array_is_float`] otherwise.
    fn array_float_tag_for(&mut self, base: Value) -> Value {
        if let Some(&tag) = self.array_float_tag.get(&base) {
            return tag;
        }
        self.array_is_float(base)
    }

    /// Tests at runtime whether the uniform value `v` is a boxed `Float` (a
    /// `KIND_FLOAT` cell — every float box carries `FAI_FLOAT_DESC`). The
    /// descriptor load is guarded by an immediate check, since an immediate is not
    /// a pointer. Used by the generic `push` to self-tag an `Array Float` from the
    /// pushed value.
    fn value_is_boxed_float(&mut self, v: Value) -> Value {
        let imm_b = self.builder.create_block();
        let boxed_b = self.builder.create_block();
        let merge_b = self.builder.create_block();
        self.builder.append_block_param(merge_b, types::I8);
        // An immediate has its low bit set; a boxed pointer has it clear.
        let bit = self.builder.ins().band_imm(v, 1);
        self.builder.ins().brif(bit, imm_b, &[], boxed_b, &[]);

        self.builder.switch_to_block(imm_b);
        self.builder.seal_block(imm_b);
        let no = self.builder.ins().iconst(types::I8, 0);
        self.builder.ins().jump(merge_b, &[no.into()]);

        self.builder.switch_to_block(boxed_b);
        self.builder.seal_block(boxed_b);
        let desc_off = i32::try_from(rt::DESC_OFFSET).expect("desc offset");
        let desc = self.builder.ins().load(types::I64, MemFlags::trusted(), v, desc_off);
        let float_desc = self.runtime_data_addr("FAI_FLOAT_DESC");
        let eq = self.builder.ins().icmp(IntCC::Equal, desc, float_desc);
        let header = self.builder.ins().atomic_load(types::I64, MemFlags::trusted(), v);
        let legacy = self.builder.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, header, 0);
        let eq = self.builder.ins().band(eq, legacy);
        self.builder.ins().jump(merge_b, &[eq.into()]);

        self.builder.switch_to_block(merge_b);
        self.builder.seal_block(merge_b);
        self.builder.block_params(merge_b)[0]
    }

    /// Stamps array `base`'s descriptor word as the float-array descriptor — the
    /// self-tag a float `push` applies so the generic runtime walkers (drop scan,
    /// equality, ordering, hashing) read its slots as raw `f64`.
    fn stamp_float_array(&mut self, base: Value) {
        let float_desc = self.runtime_data_addr("FAI_FLOAT_ARRAY_DESC");
        self.store_field(base, rt::DESC_OFFSET, float_desc);
    }

    /// `Array.unsafeGet`: an inline bounds-checked slot load. The array is borrowed.
    /// An `Int` element is read raw and a `Float` element to an `f64` (no dup/drop);
    /// any other element is the slot word with an inline tag-checked dup, so the
    /// returned reference outlives the borrowed array's drop. An out-of-bounds index
    /// aborts with the located message (the cold `fai_array_index_panic` branch),
    /// matching the runtime's checked behavior. `elem` is the get's **result type**
    /// (the element type) — a standalone type the wire form preserves, unlike the
    /// operand's projected-away `App` element.
    fn array_get_inline(&mut self, args: &[CExpr], elem: &Ty, borrowed: bool) -> Value {
        let base = self.expr(&args[0]);
        let raw_idx = self.array_index_raw(&args[1]);

        // The fact graph may prove the index is within `0..len`, so the inline
        // bounds check is redundant (the safe `get`/`set` shape, a `0..length` loop,
        // a hash-bucket mask). Eliding it removes a length load, a compare, and an
        // unreachable abort branch. In shadow mode the check is *kept* but routed to
        // a distinct abort, so generative testing catches any unsound elision.
        let proven = self.index_proven(&args[0], &args[1]);
        if proven && !self.bce_shadow {
            return self.array_get_result(base, raw_idx, elem, borrowed);
        }

        let len_off = i32::try_from(rt::ARRAY_LEN_OFFSET).expect("array length offset");
        let flags = self.array_length_flags(&args[0]);
        let len = self.builder.ins().load(types::I64, flags, base, len_off);
        // An unsigned compare, so a negative index (a huge unsigned value) is out of
        // bounds, matching the runtime's `usize` cast.
        let in_bounds = self.builder.ins().icmp(IntCC::UnsignedLessThan, raw_idx, len);

        let fast_b = self.builder.create_block();
        let oob_b = self.builder.create_block();
        self.builder.set_cold_block(oob_b);
        self.builder.ins().brif(in_bounds, fast_b, &[], oob_b, &[]);

        // Out of bounds: the located abort (never returns). When `proven` (only in shadow
        // mode), the abort is the distinct soundness-violation panic.
        self.builder.switch_to_block(oob_b);
        self.builder.seal_block(oob_b);
        let panic_sym = if proven { "fai_bce_unsound_panic" } else { "fai_array_index_panic" };
        self.runtime_fault(panic_sym, &[], false);

        // In bounds: load the slot and bring the element to its scalar/uniform form.
        self.builder.switch_to_block(fast_b);
        self.builder.seal_block(fast_b);
        self.array_get_result(base, raw_idx, elem, borrowed)
    }

    fn array_get_result(&mut self, base: Value, index: Value, elem: &Ty, borrowed: bool) -> Value {
        if borrowed {
            let (address, offset) = self.array_elem_addr(base, index);
            self.builder.ins().load(types::I64, MemFlags::trusted(), address, offset)
        } else {
            self.array_load_elem(base, index, elem)
        }
    }

    /// The owned-map entry gate: only a shared source needs a runtime copy.
    fn array_unique_inline(&mut self, args: &[CExpr]) -> Value {
        let base = self.expr(&args[0]);
        let rc =
            self.builder.ins().load(types::I64, MemFlags::trusted(), base, rt::RC_OFFSET as i32);
        let unique = self.builder.ins().icmp_imm(IntCC::Equal, rc, 1);
        let copy = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.append_block_param(done, types::I64);
        self.builder.ins().brif(unique, done, &[base.into()], copy, &[]);
        self.builder.switch_to_block(copy);
        self.builder.seal_block(copy);
        let copied = self.call1("fai_array_unique", base);
        self.builder.ins().jump(done, &[copied.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        self.builder.block_params(done)[0]
    }

    /// Moves a slot into an owned-map callback. The synthesized loop guarantees
    /// unique ownership and an in-bounds index; the hole owns no child value.
    fn array_take_inline(&mut self, args: &[CExpr], elem: &Ty) -> Value {
        let base = self.expr(&args[0]);
        let index = self.array_index_raw(&args[1]);
        if self.bce_shadow {
            self.shadow_bounds_assert(base, index);
        }
        let (addr, offset) = self.array_elem_addr(base, index);
        let slot_ty = if matches!(elem, Ty::Con(Con::Float)) { types::F64 } else { types::I64 };
        let word = self.builder.ins().load(slot_ty, MemFlags::trusted(), addr, offset);
        let hole = self.builder.ins().iconst(types::I64, rt::FAI_UNIT);
        self.builder.ins().store(MemFlags::trusted(), hole, addr, offset);
        match elem {
            Ty::Con(Con::Int) => {
                let raw = self.unbox_int_to_raw(word);
                self.mark_raw(raw)
            }
            Ty::Con(Con::Float) => word,
            _ if elem_may_be_float(elem) => self.array_load_elem_generic(base, word, elem, false),
            _ => word,
        }
    }

    /// Fills an owned-map hole. No old element remains to release, and the loop
    /// preserves the buffer's element representation and unique ownership.
    fn array_put_inline(&mut self, args: &[CExpr]) -> Value {
        let elem = args[2].ty.clone();
        let base = self.expr(&args[0]);
        let index = self.array_index_raw(&args[1]);
        let value = if matches!(elem, Ty::Con(Con::Float)) {
            let value = self.expr(&args[2]);
            self.float_field_bits(value)
        } else {
            self.expr_boxed(&args[2])
        };
        if self.bce_shadow {
            self.shadow_bounds_assert(base, index);
        }
        let (addr, offset) = self.array_elem_addr(base, index);
        if elem_may_be_float(&elem) {
            self.array_set_store_generic(base, addr, offset, value, &elem, false);
        } else {
            self.builder.ins().store(MemFlags::trusted(), value, addr, offset);
        }
        base
    }

    /// Whether the bounds-check-elimination fact graph proves the `index` atom is
    /// within `0..len(array)`, where `array` is an atom operand (a local).
    fn index_proven(&self, array: &CExpr, index: &CExpr) -> bool {
        matches!(&array.kind, ExprKind::Local(a) if self.bounds.index_in_bounds(*a, index))
    }

    /// Emits a standalone bounds check (shadow mode only) that aborts via the
    /// distinct soundness-violation panic if `raw_idx` is out of `base`'s range, so
    /// an unsound elision surfaces loudly under generative testing.
    fn shadow_bounds_assert(&mut self, base: Value, raw_idx: Value) {
        let len_off = i32::try_from(rt::ARRAY_LEN_OFFSET).expect("array length offset");
        let len = self.builder.ins().load(types::I64, MemFlags::trusted(), base, len_off);
        let in_bounds = self.builder.ins().icmp(IntCC::UnsignedLessThan, raw_idx, len);
        let ok_b = self.builder.create_block();
        let bad_b = self.builder.create_block();
        self.builder.ins().brif(in_bounds, ok_b, &[], bad_b, &[]);
        self.builder.switch_to_block(bad_b);
        self.builder.seal_block(bad_b);
        self.runtime_fault("fai_bce_unsound_panic", &[], false);
        self.builder.switch_to_block(ok_b);
        self.builder.seal_block(ok_b);
    }

    /// Loads element `raw_idx` of array `base` (no bounds check) and brings it to
    /// its scalar/uniform form: a raw `Int`, an unboxed `Float` (read straight from
    /// the raw slot — a float array stores `f64` inline, no box deref), or the slot
    /// word with an inline tag-checked dup (so it outlives the borrowed array's
    /// drop). A type-variable/erased element takes the generic path, which converts
    /// at runtime (re-boxing a raw `f64` slot of a float array).
    fn array_load_elem(&mut self, base: Value, raw_idx: Value, elem: &Ty) -> Value {
        let (addr, slot_off) = self.array_elem_addr(base, raw_idx);
        if matches!(elem, Ty::Con(Con::Float)) {
            return self.builder.ins().load(types::F64, MemFlags::trusted(), addr, slot_off);
        }
        let word = self.builder.ins().load(types::I64, MemFlags::trusted(), addr, slot_off);
        match elem {
            Ty::Con(Con::Int) => {
                // Keep the usual immediate-element scan contiguous. Full-width
                // Int boxes remain supported on the out-of-line branch.
                let raw = self.borrow_unbox_int_to_raw(word);
                self.mark_raw(raw)
            }
            _ if elem_may_be_float(elem) => self.array_load_elem_generic(base, word, elem, true),
            _ => {
                self.dup_value(word, elem);
                word
            }
        }
    }

    /// The generic (type-variable/erased element) array read: the static type
    /// cannot say whether the slot is a raw `f64` or a boxed pointer, so branch on
    /// the array's runtime self-tag. A float array's raw slot is boxed into a fresh
    /// owned `Float`; a boxed element is tag-checked-duped so it outlives the
    /// borrowed array. Both yield a uniform word. A precomputed loop-invariant
    /// self-tag for `base` is reused when available (see [`Self::array_float_tag`]).
    fn array_load_elem_generic(
        &mut self,
        base: Value,
        word: Value,
        elem: &Ty,
        borrowed: bool,
    ) -> Value {
        let is_float = self.array_float_tag_for(base);
        let box_b = self.builder.create_block();
        let dup_b = self.builder.create_block();
        let merge_b = self.builder.create_block();
        self.builder.append_block_param(merge_b, types::I64);
        // The re-box arm holds an allocating call (`fai_box_float`); a generic array
        // is far more often a boxed-element one than an (unboxed) float one, so mark
        // it cold so the backend lays it out of line and keeps the call's clobbers off
        // the hot boxed/immediate read path. With the self-tag hoisted out of the
        // per-element load (see [`Self::array_float_tag`]) this tightens a generic
        // in-place sort/traversal over a non-float array — the common case — at the
        // cost of the rarer generic float-array read taking the out-of-line path.
        self.builder.set_cold_block(box_b);
        self.builder.ins().brif(is_float, box_b, &[], dup_b, &[]);

        // Float array: the slot holds raw `f64` bits; box a fresh owned `Float`.
        self.builder.switch_to_block(box_b);
        self.builder.seal_block(box_b);
        let boxed = self.call1("fai_box_float", word);
        self.builder.ins().jump(merge_b, &[boxed.into()]);

        // Boxed-element array: dup the slot pointer (an immediate dups as a no-op).
        self.builder.switch_to_block(dup_b);
        self.builder.seal_block(dup_b);
        if borrowed {
            self.dup_value(word, elem);
        }
        self.builder.ins().jump(merge_b, &[word.into()]);

        self.builder.switch_to_block(merge_b);
        self.builder.seal_block(merge_b);
        self.builder.block_params(merge_b)[0]
    }

    /// Only a local count of one permits mutation: the array may acquire
    /// children that would require publication at the next task boundary.
    /// The array header has no compact metadata. Keep all atomic states,
    /// including a single remaining shared owner, on the runtime path.
    fn array_local_owner(&mut self, base: Value) -> Value {
        let rc = if self.concurrent {
            self.builder.ins().atomic_load(types::I64, MemFlags::trusted(), base)
        } else {
            self.load_slot(base, rt::RC_OFFSET / 8)
        };
        self.builder.ins().icmp_imm(IntCC::Equal, rc, 1)
    }

    /// `Array.unsafeSet`: an inline in-place store when the array is uniquely owned
    /// and the index is in bounds; otherwise the runtime `fai_array_set`, which
    /// copies a shared array and aborts (located) on an out-of-bounds index. The
    /// array and the new value are consumed (their ownership flows into the result /
    /// the slot); the overwritten old element is released inline (classified by the
    /// new value's type — the element type, which the wire form preserves as a
    /// standalone type, unlike the operand's projected-away `App` element).
    fn array_set_inline(&mut self, args: &[CExpr]) -> Value {
        let elem = args[2].ty.clone();
        let concrete_float = matches!(elem, Ty::Con(Con::Float));
        let base = self.expr(&args[0]);
        let raw_idx = self.array_index_raw(&args[1]);
        // A concrete float element is stored as raw `f64` bits; otherwise a uniform
        // word (a generic element converts at runtime in the fast path).
        let value = if concrete_float {
            let v = self.expr(&args[2]);
            self.float_field_bits(v)
        } else {
            self.expr_boxed(&args[2])
        };

        let len_off = i32::try_from(rt::ARRAY_LEN_OFFSET).expect("array length offset");
        let known_unique = !self.concurrent
            && matches!(args[0].kind, ExprKind::Local(local) if self.unique_array_locals.contains(&local));
        let proven = self.index_proven(&args[0], &args[1]);
        if proven && self.bce_shadow {
            self.shadow_bounds_assert(base, raw_idx);
        }
        if known_unique && proven {
            self.array_set_store_inline(base, raw_idx, value, &elem);
            return base;
        }
        let unique = if known_unique {
            self.builder.ins().iconst(types::I8, 1)
        } else {
            self.array_local_owner(base)
        };

        // When the index is provably in range, the in-place fast path is gated on
        // uniqueness alone; the slow runtime path then handles only the shared-copy
        // case (its own bounds check never fires). In shadow mode the bounds check is
        // re-asserted standalone, routing a violation to the distinct abort.
        let fast = if proven {
            unique
        } else {
            let len = self.builder.ins().load(types::I64, MemFlags::trusted(), base, len_off);
            let in_bounds = self.builder.ins().icmp(IntCC::UnsignedLessThan, raw_idx, len);
            self.builder.ins().band(in_bounds, unique)
        };

        let fast_b = self.builder.create_block();
        let slow_b = self.builder.create_block();
        let merge_b = self.builder.create_block();
        self.builder.append_block_param(merge_b, types::I64);
        self.builder.ins().brif(fast, fast_b, &[], slow_b, &[]);

        // Fast path: overwrite the slot in place.
        self.builder.switch_to_block(fast_b);
        self.builder.seal_block(fast_b);
        self.array_set_store_inline(base, raw_idx, value, &elem);
        self.builder.ins().jump(merge_b, &[base.into()]);

        // Slow path: the runtime copies a shared array and aborts on a bad index.
        self.builder.switch_to_block(slow_b);
        self.builder.seal_block(slow_b);
        let tagged_idx = self.box_or_tag_int(raw_idx);
        // The runtime expects a uniform value: a concrete float's raw bits are
        // re-boxed here (the cold uniqueness-loss path) and the runtime re-unboxes
        // into the float array's raw slot.
        let arg = if concrete_float { self.call1("fai_box_float", value) } else { value };
        let f = self.runtime("fai_array_set", 3, true);
        let call = self.builder.ins().call(f, &[base, tagged_idx, arg]);
        let copied = self.builder.inst_results(call)[0];
        self.builder.ins().jump(merge_b, &[copied.into()]);

        self.builder.switch_to_block(merge_b);
        self.builder.seal_block(merge_b);
        self.builder.block_params(merge_b)[0]
    }

    fn array_set_store_inline(&mut self, base: Value, index: Value, value: Value, elem: &Ty) {
        let (addr, slot_off) = self.array_elem_addr(base, index);
        if matches!(elem, Ty::Con(Con::Float)) {
            self.builder.ins().store(MemFlags::trusted(), value, addr, slot_off);
        } else if elem_may_be_float(elem) {
            self.array_set_store_generic(base, addr, slot_off, value, elem, true);
        } else {
            let old = self.builder.ins().load(types::I64, MemFlags::trusted(), addr, slot_off);
            self.builder.ins().store(MemFlags::trusted(), value, addr, slot_off);
            self.drop_value(old, elem);
        }
    }

    /// The generic (type-variable element) in-place set store: branch on the
    /// array's runtime self-tag. A float array stores the boxed value's raw bits
    /// (freeing the box; the old raw slot carries no count); a boxed array stores
    /// the word and releases the old element.
    fn array_set_store_generic(
        &mut self,
        base: Value,
        addr: Value,
        slot_off: i32,
        value: Value,
        elem: &Ty,
        release_old: bool,
    ) {
        let is_float = self.array_float_tag_for(base);
        let float_b = self.builder.create_block();
        let boxed_b = self.builder.create_block();
        let cont_b = self.builder.create_block();
        self.builder.ins().brif(is_float, float_b, &[], boxed_b, &[]);

        // Float array: store the boxed value's raw bits and free the box.
        self.builder.switch_to_block(float_b);
        self.builder.seal_block(float_b);
        let bits = self.float_field_bits(value);
        self.builder.ins().store(MemFlags::trusted(), bits, addr, slot_off);
        self.builder.ins().jump(cont_b, &[]);

        // Boxed array: store the new word, releasing the old element.
        self.builder.switch_to_block(boxed_b);
        self.builder.seal_block(boxed_b);
        let old = release_old
            .then(|| self.builder.ins().load(types::I64, MemFlags::trusted(), addr, slot_off));
        self.builder.ins().store(MemFlags::trusted(), value, addr, slot_off);
        if let Some(old) = old {
            self.drop_value(old, elem);
        }
        self.builder.ins().jump(cont_b, &[]);

        self.builder.switch_to_block(cont_b);
        self.builder.seal_block(cont_b);
    }

    /// Appends within a private builder's reserved capacity. The producer bound
    /// covers every possible output, and callbacks cannot access this fresh
    /// accumulator. Only the initialized prefix is owned, including after calls.
    fn array_push_reserved_inline(&mut self, args: &[CExpr]) -> Value {
        let concrete_float = matches!(args[1].ty, Ty::Con(Con::Float));
        let generic = elem_may_be_float(&args[1].ty);
        let base = self.expr(&args[0]);
        let value = if concrete_float {
            let value = self.expr(&args[1]);
            self.float_field_bits(value)
        } else {
            self.expr_boxed(&args[1])
        };
        let len_off = rt::ARRAY_LEN_OFFSET as i32;
        let len = self.builder.ins().load(types::I64, MemFlags::trusted(), base, len_off);
        if cfg!(debug_assertions) || self.bce_shadow {
            let rc = self.builder.ins().load(
                types::I64,
                MemFlags::trusted(),
                base,
                rt::RC_OFFSET as i32,
            );
            let size = self.builder.ins().load(
                types::I64,
                MemFlags::trusted(),
                base,
                rt::SIZE_OFFSET as i32,
            );
            let bytes = self.builder.ins().iadd_imm(size, -(rt::ARRAY_ELEMS_OFFSET as i64));
            let capacity = self.builder.ins().ushr_imm(bytes, 3);
            let unique = self.builder.ins().icmp_imm(IntCC::Equal, rc, 1);
            let fits = self.builder.ins().icmp(IntCC::UnsignedLessThan, len, capacity);
            let valid = self.builder.ins().band(unique, fits);
            let store = self.builder.create_block();
            let invalid = self.builder.create_block();
            self.builder.set_cold_block(invalid);
            self.builder.ins().brif(valid, store, &[], invalid, &[]);
            self.builder.switch_to_block(invalid);
            self.builder.seal_block(invalid);
            self.runtime_fault("fai_bce_unsound_panic", &[], false);
            self.builder.switch_to_block(store);
            self.builder.seal_block(store);
        }
        let (address, offset) = self.array_elem_addr(base, len);
        self.array_push_store(base, address, offset, value, concrete_float, generic);
        let next = self.builder.ins().iadd_imm(len, 1);
        self.builder.ins().store(MemFlags::trusted(), next, base, len_off);
        base
    }

    /// `Array.push`. The array and value are consumed; capacity is derived from the
    /// allocation size (`(size - ELEMS) / 8`). Three paths:
    ///
    /// - **unique, room to spare** — write the spare slot at `len` and bump the
    ///   length, in place.
    /// - **unique, full** — grow in the runtime for scheduled code. Otherwise
    ///   inline a fresh, larger pooled buffer, move the
    ///   elements over (ownership transfers, no dup/drop), append the new element,
    ///   then reclaim the old buffer inline (its children moved out). The grow
    ///   factor matches the runtime (double, from a base of 4).
    /// - **shared** — the runtime `fai_array_push`, which copies the shared buffer.
    fn array_push_inline(&mut self, args: &[CExpr]) -> Value {
        let concrete_float = matches!(args[1].ty, Ty::Con(Con::Float));
        let generic = elem_may_be_float(&args[1].ty);
        let base = self.expr(&args[0]);
        // A concrete float element is the raw `f64` bits; otherwise a uniform word
        // (a generic element converts at runtime in the in-place / grow paths).
        let value = if concrete_float {
            let v = self.expr(&args[1]);
            self.float_field_bits(v)
        } else {
            self.expr_boxed(&args[1])
        };

        let len_off = i32::try_from(rt::ARRAY_LEN_OFFSET).expect("array length offset");
        let size_off = i32::try_from(rt::SIZE_OFFSET).expect("size offset");
        let elems_bytes = i64::try_from(rt::ARRAY_ELEMS_OFFSET).expect("array elems offset");

        let len = self.builder.ins().load(types::I64, MemFlags::trusted(), base, len_off);
        let unique = self.array_local_owner(base);
        let size = self.builder.ins().load(types::I64, MemFlags::trusted(), base, size_off);
        // cap = (size - ARRAY_ELEMS_OFFSET) / 8
        let usable = self.builder.ins().iadd_imm(size, -elems_bytes);
        let cap = self.builder.ins().ushr_imm(usable, 3);
        let has_room = self.builder.ins().icmp(IntCC::UnsignedLessThan, len, cap);
        // The new length, used by both unique paths; computed here so it dominates
        // them (the entry block dominates the whole append).
        let len1 = self.builder.ins().iadd_imm(len, 1);

        let fast_b = self.builder.create_block();
        let shared_b = self.builder.create_block();
        let merge_b = self.builder.create_block();
        self.builder.append_block_param(merge_b, types::I64);
        let grow = if self.concurrent {
            let fits = self.builder.ins().band(unique, has_room);
            self.builder.ins().brif(fits, fast_b, &[], shared_b, &[]);
            None
        } else {
            let unique_b = self.builder.create_block();
            let grow_b = self.builder.create_block();
            self.builder.ins().brif(unique, unique_b, &[], shared_b, &[]);
            self.builder.switch_to_block(unique_b);
            self.builder.seal_block(unique_b);
            self.builder.ins().brif(has_room, fast_b, &[], grow_b, &[]);
            Some(grow_b)
        };

        // Fast path: write the spare slot at `len` and bump the length.
        self.builder.switch_to_block(fast_b);
        self.builder.seal_block(fast_b);
        let (addr, slot_off) = self.array_elem_addr(base, len);
        self.array_push_store(base, addr, slot_off, value, concrete_float, generic);
        self.builder.ins().store(MemFlags::trusted(), len1, base, len_off);
        self.builder.ins().jump(merge_b, &[base.into()]);

        if let Some(grow_b) = grow {
            // Grow path (unique but full, so `len == cap`): a fresh buffer of double the
            // capacity (4 from empty), the elements moved over, the new element
            // appended, and the old buffer reclaimed.
            self.builder.switch_to_block(grow_b);
            self.builder.seal_block(grow_b);
            self.check_array_capacity(len1);
            let is_empty = self.builder.ins().icmp_imm(IntCC::Equal, cap, 0);
            let doubled = self.builder.ins().ishl_imm(cap, 1);
            let four = self.builder.ins().iconst(types::I64, 4);
            let new_cap = self.builder.ins().select(is_empty, four, doubled);
            let max = i64::try_from(rt::MAX_ARRAY_CAPACITY).expect("maximum array capacity");
            let max = self.builder.ins().iconst(types::I64, max);
            let new_cap = self.builder.ins().umin(new_cap, max);
            let new_bytes = self.builder.ins().ishl_imm(new_cap, 3);
            let new_size = self.builder.ins().iadd_imm(new_bytes, elems_bytes);
            let grown = self.inline_alloc_array(new_size);
            self.copy_array_elems(base, grown, len);
            let (gaddr, gslot) = self.array_elem_addr(grown, len);
            self.array_push_store(grown, gaddr, gslot, value, concrete_float, generic);
            self.builder.ins().store(MemFlags::trusted(), len1, grown, len_off);
            self.inline_free_array(base, size);
            self.builder.ins().jump(merge_b, &[grown.into()]);
        }

        // The runtime copies a shared buffer or grows a full local one.
        self.builder.switch_to_block(shared_b);
        self.builder.seal_block(shared_b);
        // The runtime expects a uniform value: a concrete float's raw bits are
        // re-boxed here (the cold uniqueness-loss path) and the runtime self-tags.
        let arg = if concrete_float { self.call1("fai_box_float", value) } else { value };
        let f = self.runtime("fai_array_push", 2, true);
        let call = self.builder.ins().call(f, &[base, arg]);
        let copied = self.builder.inst_results(call)[0];
        self.builder.ins().jump(merge_b, &[copied.into()]);

        self.builder.switch_to_block(merge_b);
        self.builder.seal_block(merge_b);
        self.builder.block_params(merge_b)[0]
    }

    /// Writes a pushed element into a slot, self-tagging a float array. A concrete
    /// float element's raw bits are stored and the array stamped; a generic element
    /// branches on whether the pushed value is a boxed float at runtime; a concrete
    /// boxed/`Int` element is stored as-is.
    fn array_push_store(
        &mut self,
        obj: Value,
        addr: Value,
        slot_off: i32,
        value: Value,
        concrete_float: bool,
        generic: bool,
    ) {
        if concrete_float {
            // `value` is the raw `f64` bits.
            self.builder.ins().store(MemFlags::trusted(), value, addr, slot_off);
            self.stamp_float_array(obj);
        } else if generic {
            self.array_push_store_generic(obj, addr, slot_off, value);
        } else {
            self.builder.ins().store(MemFlags::trusted(), value, addr, slot_off);
        }
    }

    /// The generic (type-variable element) push store: a boxed-`Float` value marks
    /// (and self-tags) an `Array Float` — store its raw bits, free the box, and
    /// stamp the buffer; any other value is stored as a uniform word.
    fn array_push_store_generic(&mut self, obj: Value, addr: Value, slot_off: i32, value: Value) {
        let is_float = self.value_is_boxed_float(value);
        let float_b = self.builder.create_block();
        let boxed_b = self.builder.create_block();
        let cont_b = self.builder.create_block();
        self.builder.ins().brif(is_float, float_b, &[], boxed_b, &[]);

        // A boxed float: store its raw bits, freeing the box, and self-tag.
        self.builder.switch_to_block(float_b);
        self.builder.seal_block(float_b);
        let bits = self.float_field_bits(value);
        self.builder.ins().store(MemFlags::trusted(), bits, addr, slot_off);
        self.stamp_float_array(obj);
        self.builder.ins().jump(cont_b, &[]);

        // Any other value: a uniform word.
        self.builder.switch_to_block(boxed_b);
        self.builder.seal_block(boxed_b);
        self.builder.ins().store(MemFlags::trusted(), value, addr, slot_off);
        self.builder.ins().jump(cont_b, &[]);

        self.builder.switch_to_block(cont_b);
        self.builder.seal_block(cont_b);
    }

    /// Emits a loop copying `count` element slots from array `src` to array `dst`
    /// (the words at `ARRAY_ELEMS_OFFSET + i*8` for `i in 0..count`), a plain word
    /// move with no reference-count traffic — used by the push-grow path, where
    /// ownership of the elements transfers from the old buffer to the new. Leaves
    /// the builder positioned at the (sealed) block following the loop.
    fn copy_array_elems(&mut self, src: Value, dst: Value, count: Value) {
        let slot_off = i32::try_from(rt::ARRAY_ELEMS_OFFSET).expect("array elems offset");
        let header = self.builder.create_block();
        self.builder.append_block_param(header, types::I64);
        let body = self.builder.create_block();
        let after = self.builder.create_block();

        let zero = self.builder.ins().iconst(types::I64, 0);
        self.builder.ins().jump(header, &[zero.into()]);

        // Header: continue while `i < count`. Sealed only after the body's back-edge
        // is emitted below (its two predecessors are the entry jump and that edge).
        self.builder.switch_to_block(header);
        let i = self.builder.block_params(header)[0];
        let more = self.builder.ins().icmp(IntCC::UnsignedLessThan, i, count);
        self.builder.ins().brif(more, body, &[], after, &[]);

        self.builder.switch_to_block(body);
        self.builder.seal_block(body);
        let byte = self.builder.ins().ishl_imm(i, 3);
        let sa = self.builder.ins().iadd(src, byte);
        let da = self.builder.ins().iadd(dst, byte);
        let w = self.builder.ins().load(types::I64, MemFlags::trusted(), sa, slot_off);
        self.builder.ins().store(MemFlags::trusted(), w, da, slot_off);
        let i1 = self.builder.ins().iadd_imm(i, 1);
        self.builder.ins().jump(header, &[i1.into()]);
        self.builder.seal_block(header);

        self.builder.switch_to_block(after);
        self.builder.seal_block(after);
    }

    /// Compiles a `Float` primitive. With unboxed `f64` operands these are inline
    /// machine instructions (`fadd`, `fneg`, `sqrt`, `fcvt*`, bit reinterpretation)
    /// with no allocation; a boxed operand or result (the uniform fallback, e.g.
    /// the mutual-recursion combined function) routes to the out-of-line runtime
    /// float call instead. Returns `None` for non-float primitives.
    fn float_prim(&mut self, op: Prim, args: &[CExpr], result_ty: &Ty) -> Option<Value> {
        Some(match op {
            Prim::FloatAdd => self.float_binop(op, args, FloatBinop::Add),
            Prim::FloatSub => self.float_binop(op, args, FloatBinop::Sub),
            Prim::FloatNeg => self.float_neg(args),
            Prim::FloatMul => self.float_binop(op, args, FloatBinop::Mul),
            Prim::FloatDiv => self.float_binop(op, args, FloatBinop::Div),
            Prim::FloatLt => self.float_compare_op(op, args, IntCC::SignedLessThan),
            Prim::FloatLe => self.float_compare_op(op, args, IntCC::SignedLessThanOrEqual),
            Prim::FloatGt => self.float_compare_op(op, args, IntCC::SignedGreaterThan),
            Prim::FloatGe => self.float_compare_op(op, args, IntCC::SignedGreaterThanOrEqual),
            Prim::Sqrt => self.float_sqrt(op, args),
            Prim::IntToFloat => self.int_to_float(op, args, result_ty),
            Prim::FloatToInt => self.float_to_int(op, args),
            Prim::FloatFromBits => self.float_from_bits(op, args, result_ty),
            Prim::FloatToBits => self.float_to_bits(op, args),
            Prim::FloatToString => self.float_to_string(op, args),
            _ => return None,
        })
    }

    /// `+ - * /` on `Float`: inline `f64` arithmetic on unboxed operands; the
    /// runtime float op on boxed operands.
    fn float_binop(&mut self, op: Prim, args: &[CExpr], bop: FloatBinop) -> Value {
        let a = self.expr(&args[0]);
        let b = self.expr(&args[1]);
        if self.is_f64(a) && self.is_f64(b) {
            match bop {
                FloatBinop::Add => self.builder.ins().fadd(a, b),
                FloatBinop::Sub => self.builder.ins().fsub(a, b),
                FloatBinop::Mul => {
                    if self.float_literal_bits(a) == Some(2.0f64.to_bits()) {
                        self.builder.ins().fadd(b, b)
                    } else if self.float_literal_bits(b) == Some(2.0f64.to_bits()) {
                        self.builder.ins().fadd(a, a)
                    } else {
                        self.builder.ins().fmul(a, b)
                    }
                }
                FloatBinop::Div => self.builder.ins().fdiv(a, b),
            }
        } else {
            let a = self.ensure_boxed(a);
            let b = self.ensure_boxed(b);
            self.prim_runtime_call(op, &[a, b])
        }
    }

    fn float_neg(&mut self, args: &[CExpr]) -> Value {
        let value = self.expr(&args[0]);
        if self.is_f64(value) {
            self.builder.ins().fneg(value)
        } else {
            let boxed = self.ensure_boxed(value);
            self.prim_runtime_call(Prim::FloatNeg, &[boxed])
        }
    }

    /// A signed integer key ordered exactly as IEEE totalOrder (`f64::total_cmp`).
    fn float_order_key(&mut self, value: Value) -> Value {
        let bits = self.f64_to_i64(value);
        let sign = self.builder.ins().sshr_imm(bits, 63);
        let mask = self.builder.ins().ushr_imm(sign, 1);
        self.builder.ins().bxor(bits, mask)
    }

    fn float_literal_bits(&self, value: Value) -> Option<u64> {
        use cranelift_codegen::ir::{InstructionData, Opcode};
        let mut value = value;
        let mut sign = 0;
        for _ in 0..8 {
            let value_id = self.builder.func.dfg.resolve_aliases(value);
            let inst = self.builder.func.dfg.value_def(value_id).inst()?;
            match self.builder.func.dfg.insts[inst] {
                InstructionData::UnaryIeee64 { imm, .. } => return Some(imm.bits() ^ sign),
                InstructionData::Unary { opcode: Opcode::Fneg, arg } => {
                    sign ^= 1u64 << 63;
                    value = arg;
                }
                _ => return None,
            }
        }
        None
    }

    /// `< <= > >=` on `Float`: the structural total order, including signed zeros
    /// and NaN sign/payload bits, in both raw and boxed representations.
    fn float_compare_op(&mut self, op: Prim, args: &[CExpr], cc: IntCC) -> Value {
        let a = self.expr(&args[0]);
        let b = self.expr(&args[1]);
        if self.is_f64(a) && self.is_f64(b) {
            if let Some(bits) = self.float_literal_bits(a).or_else(|| self.float_literal_bits(b)) {
                // Against a nonnegative constant, signed bit order is totalOrder.
                // Against a negative one, reversed unsigned bit order is totalOrder.
                let cc = if bits >> 63 == 0 {
                    cc
                } else {
                    match cc {
                        IntCC::SignedLessThan => IntCC::UnsignedGreaterThan,
                        IntCC::SignedLessThanOrEqual => IntCC::UnsignedGreaterThanOrEqual,
                        IntCC::SignedGreaterThan => IntCC::UnsignedLessThan,
                        IntCC::SignedGreaterThanOrEqual => IntCC::UnsignedLessThanOrEqual,
                        other => other,
                    }
                };
                let a = self.f64_to_i64(a);
                let b = self.f64_to_i64(b);
                let c = self.builder.ins().icmp(cc, a, b);
                return self.tag_bool(c);
            }
            let a = self.float_order_key(a);
            let b = self.float_order_key(b);
            let c = self.builder.ins().icmp(cc, a, b);
            self.tag_bool(c)
        } else {
            let a = self.ensure_boxed(a);
            let b = self.ensure_boxed(b);
            self.prim_runtime_call(op, &[a, b])
        }
    }

    /// `sqrt`: inline on an unboxed operand; the runtime `fai_sqrt` on a boxed one.
    fn float_sqrt(&mut self, op: Prim, args: &[CExpr]) -> Value {
        let a = self.expr(&args[0]);
        if self.is_f64(a) {
            self.builder.ins().sqrt(a)
        } else {
            let a = self.ensure_boxed(a);
            self.prim_runtime_call(op, &[a])
        }
    }

    /// `Int.toFloat`: inline `fcvt_from_sint` to an unboxed `f64` when the result
    /// is unboxed; otherwise the runtime `fai_int_to_float` (boxed result).
    fn int_to_float(&mut self, op: Prim, args: &[CExpr], result_ty: &Ty) -> Value {
        if matches!(result_ty, Ty::Con(Con::Float)) {
            let n = self.expr(&args[0]);
            let raw = self.as_raw_int(n);
            self.builder.ins().fcvt_from_sint(types::F64, raw)
        } else {
            let n = self.expr_boxed(&args[0]);
            self.prim_runtime_call(op, &[n])
        }
    }

    /// `Float.toInt` (truncating, saturating like the runtime's `as i64`): inline
    /// `fcvt_to_sint_sat` on an unboxed operand; the runtime call on a boxed one.
    fn float_to_int(&mut self, op: Prim, args: &[CExpr]) -> Value {
        let a = self.expr(&args[0]);
        if self.is_f64(a) {
            let raw = self.builder.ins().fcvt_to_sint_sat(types::I64, a);
            // The `Int` result flows on raw (tagged/boxed only at a uniform slot).
            self.mark_raw(raw)
        } else {
            let a = self.ensure_boxed(a);
            self.prim_runtime_call(op, &[a])
        }
    }

    /// `Float.fromBits`: reinterpret an `Int`'s bits as an unboxed `f64` when the
    /// result is unboxed; otherwise the runtime call (boxed result).
    fn float_from_bits(&mut self, op: Prim, args: &[CExpr], result_ty: &Ty) -> Value {
        if matches!(result_ty, Ty::Con(Con::Float)) {
            let n = self.expr(&args[0]);
            let raw = self.as_raw_int(n);
            self.i64_to_f64(raw)
        } else {
            let n = self.expr_boxed(&args[0]);
            self.prim_runtime_call(op, &[n])
        }
    }

    /// `Float.toBits`: reinterpret an unboxed `f64`'s bits as an `Int`; the runtime
    /// call on a boxed operand.
    fn float_to_bits(&mut self, op: Prim, args: &[CExpr]) -> Value {
        let a = self.expr(&args[0]);
        if self.is_f64(a) {
            let raw = self.f64_to_i64(a);
            // The `Int` result flows on raw (tagged/boxed only at a uniform slot).
            self.mark_raw(raw)
        } else {
            let a = self.ensure_boxed(a);
            self.prim_runtime_call(op, &[a])
        }
    }

    /// `Float.toString`: the runtime renderer takes a boxed `Float`, so an unboxed
    /// operand is boxed in (a cold path — rendering allocates anyway).
    fn float_to_string(&mut self, op: Prim, args: &[CExpr]) -> Value {
        let a = self.expr_boxed(&args[0]);
        self.prim_runtime_call(op, &[a])
    }

    /// Reads an `Int` operand's raw 64-bit value, consuming it: an immediate is
    /// untagged; a boxed (large) `Int` is read from its cell and released.
    fn unbox_int_to_raw(&mut self, n: Value) -> Value {
        let imm_b = self.builder.create_block();
        let box_b = self.builder.create_block();
        let merge_b = self.builder.create_block();
        self.builder.append_block_param(merge_b, types::I64);
        let bit = self.builder.ins().band_imm(n, 1);
        self.builder.ins().brif(bit, imm_b, &[], box_b, &[]);

        self.builder.switch_to_block(imm_b);
        self.builder.seal_block(imm_b);
        let imm = self.builder.ins().sshr_imm(n, 1);
        self.builder.ins().jump(merge_b, &[imm.into()]);

        self.builder.switch_to_block(box_b);
        self.builder.seal_block(box_b);
        let off = i32::try_from(rt::INT_VALUE_OFFSET).expect("int value offset");
        let val = self.builder.ins().load(types::I64, MemFlags::trusted(), n, off);
        self.call_drop(n);
        self.builder.ins().jump(merge_b, &[val.into()]);

        self.builder.switch_to_block(merge_b);
        self.builder.seal_block(merge_b);
        self.builder.block_params(merge_b)[0]
    }

    /// Tags a raw `i64` as an immediate `Int` when it fits the 63-bit range, else
    /// boxes it (mirroring the runtime's `fai_box_int` boundary).
    fn box_or_tag_int(&mut self, raw: Value) -> Value {
        let box_b = self.builder.create_block();
        let merge_b = self.builder.create_block();
        self.builder.append_block_param(merge_b, types::I64);
        // `raw << 1` overflows exactly when `raw` no longer fits the immediate.
        let (shifted, overflow) = self.builder.ins().sadd_overflow(raw, raw);
        let tagged = self.builder.ins().bor_imm(shifted, 1);
        self.builder.ins().brif(overflow, box_b, &[], merge_b, &[tagged.into()]);

        self.builder.switch_to_block(box_b);
        self.builder.seal_block(box_b);
        let boxed = self.call1("fai_box_int", raw);
        self.builder.ins().jump(merge_b, &[boxed.into()]);

        self.builder.switch_to_block(merge_b);
        self.builder.seal_block(merge_b);
        self.builder.block_params(merge_b)[0]
    }

    /// Compiles an integer/boolean primitive to inline machine code when its
    /// operands are immediates, or returns `None` for the primitives that stay
    /// out-of-line runtime calls (the float operations, structural/string
    /// operations on boxed values, capabilities).
    ///
    /// The fast path mirrors the runtime (`unbox_int` / operate / `fai_box_int`):
    /// it untags the operands, runs the native operation, and re-tags — branching
    /// to the same runtime call as a fallback whenever an operand is boxed (a
    /// large `Int`) or the result no longer fits the 63-bit immediate. Operands
    /// are evaluated **once, up front, in source order**; the fast and fallback
    /// paths reuse those values.
    ///
    /// In the fast path both operands are immediates, so the operand drops the
    /// primitive would otherwise perform are no-ops and are correctly omitted; a
    /// boxed operand always takes the fallback, which consumes it. Equality and
    /// ordering are inlined only for immediate-representable operand types; other
    /// types keep the structural runtime path (including its operand borrowing).
    fn inline_prim(&mut self, op: Prim, args: &[CExpr]) -> Option<Value> {
        match op {
            Prim::IntAdd => Some(self.inline_arith(op, args, FitsOp::Add)),
            Prim::IntSub => Some(self.inline_arith(op, args, FitsOp::Sub)),
            Prim::IntMul => Some(self.inline_arith(op, args, FitsOp::Mul)),
            Prim::IntDiv => Some(self.inline_divrem(op, args, true)),
            Prim::IntRem => Some(self.inline_divrem(op, args, false)),
            Prim::IntShl => Some(self.inline_arith(op, args, FitsOp::Shl)),
            Prim::IntShr => Some(self.inline_arith(op, args, FitsOp::Shr)),
            Prim::IntShrLogical => Some(self.inline_arith(op, args, FitsOp::Ushr)),
            Prim::IntAnd => Some(self.inline_bitwise(op, args, BitOp::And)),
            Prim::IntOr => Some(self.inline_bitwise(op, args, BitOp::Or)),
            Prim::IntXor => Some(self.inline_bitwise(op, args, BitOp::Xor)),
            Prim::IntComplement => Some(self.inline_complement(op, args)),
            Prim::IntLt => Some(self.inline_cmp(op, args, IntCC::SignedLessThan)),
            Prim::IntLe => Some(self.inline_cmp(op, args, IntCC::SignedLessThanOrEqual)),
            Prim::IntGt => Some(self.inline_cmp(op, args, IntCC::SignedGreaterThan)),
            Prim::IntGe => Some(self.inline_cmp(op, args, IntCC::SignedGreaterThanOrEqual)),
            Prim::Not => Some(self.inline_not(args)),
            Prim::Eq => self.inline_eq(op, args),
            Prim::Compare => self.inline_compare(op, args),
            Prim::Hash => self.inline_hash(op, args),
            _ => None,
        }
    }

    /// Strips the immediate tag: an immediate `Int`/`Char`/`Bool` is encoded as
    /// `value << 1 | 1`, so the value is an arithmetic right shift by one.
    fn untag(&mut self, v: Value) -> Value {
        self.builder.ins().sshr_imm(v, 1)
    }

    /// Re-applies the immediate `Int` tag to a raw value (`value << 1 | 1`).
    fn tag_int(&mut self, raw: Value) -> Value {
        let shifted = self.builder.ins().ishl_imm(raw, 1);
        self.builder.ins().bor_imm(shifted, 1)
    }

    /// Tags a Cranelift comparison result (an `I8` `0`/`1`) as a `Bool` immediate
    /// (`false` = `1`, `true` = `3`, i.e. `value << 1 | 1`).
    fn tag_bool(&mut self, cmp: Value) -> Value {
        let wide = self.builder.ins().uextend(types::I64, cmp);
        let tagged = self.tag_int(wide);
        self.bool_predicates.insert(tagged, cmp);
        tagged
    }

    /// Resolves trivial SSA aliases without inventing facts for joins or loop
    /// parameters. Unknown Bool values keep the ordinary tagged-value test.
    fn truth_value(&mut self, value: Value) -> Value {
        let value = self.builder.func.dfg.resolve_aliases(value);
        if let Some(&predicate) = self.bool_predicates.get(&value) {
            return predicate;
        }
        self.builder.ins().icmp_imm(IntCC::NotEqual, value, 1)
    }

    /// Forward only across the binding itself, never past another operation. The
    /// scalar Bool has no ownership payload; its producing expression keeps all
    /// effects, traps and reference-count operations in their original order.
    fn forward_boolean(&mut self, local: LocalId, value: &CExpr, body: &CExpr) -> bool {
        if value.ty != Ty::bool()
            || !self.single_use_booleans.contains(&local)
            || !crate::boolean::immediate_test(body, local)
            || !crate::boolean::take_budget(value, &mut self.boolean_copy_budget)
        {
            return false;
        }
        self.pending_booleans.insert(local, value.clone());
        true
    }

    /// Emit a Boolean expression directly to shared true/false destinations.
    /// Each branch retains its own fact scope and its original ownership actions.
    fn boolean_branch(&mut self, expression: &CExpr, yes: Block, no: Block) {
        if let Some(body) = self.ownership_prefix(expression) {
            self.boolean_branch(body, yes, no);
            return;
        }
        match &expression.kind {
            ExprKind::Lit(Lit::Bool(value)) => {
                self.builder.ins().jump(if *value { yes } else { no }, &[]);
            }
            ExprKind::Local(local) if self.pending_booleans.contains_key(local) => {
                let value = self.pending_booleans.remove(local).expect("pending Boolean");
                self.boolean_branch(&value, yes, no);
                self.bce_transfer(*local, &value);
            }
            ExprKind::Prim { op: Prim::Not, args } if args.len() == 1 => {
                self.boolean_branch(&args[0], no, yes);
            }
            ExprKind::If { cond, then, els } => {
                let then_block = self.builder.create_block();
                let else_block = self.builder.create_block();
                self.boolean_branch(cond, then_block, else_block);
                let saved_bounds = self.bounds.clone();
                let saved_tags = self.known_tags.clone();

                self.builder.switch_to_block(then_block);
                self.builder.seal_block(then_block);
                self.bounds.refine(cond, true);
                self.refine_tag(cond, true);
                self.boolean_branch(then, yes, no);

                self.builder.switch_to_block(else_block);
                self.builder.seal_block(else_block);
                self.bounds = saved_bounds.clone();
                self.known_tags = saved_tags.clone();
                self.bounds.refine(cond, false);
                self.refine_tag(cond, false);
                self.boolean_branch(els, yes, no);

                self.bounds = saved_bounds;
                self.known_tags = saved_tags;
            }
            ExprKind::Let { local, value, body } => {
                if let Some(next) = self.fold_callback_comparison(*local, value, body) {
                    self.boolean_branch(next, yes, no);
                    return;
                }
                if !self.forward_boolean(*local, value, body) {
                    self.bind_let(*local, value);
                }
                self.boolean_branch(body, yes, no);
            }
            ExprKind::Dup { local, body } => {
                self.dup_local(*local);
                self.boolean_branch(body, yes, no);
            }
            ExprKind::Drop { local, body } => {
                self.drop_local(*local);
                self.boolean_branch(body, yes, no);
            }
            ExprKind::Reset { value, token, body } => {
                let value = self.reset_data(value);
                self.define_var(*token, value);
                self.boolean_branch(body, yes, no);
            }
            ExprKind::FreeReuse { token, body } => {
                let token = self.use_var(*token);
                let free = self.runtime("fai_free_reuse", 1, false);
                self.builder.ins().call(free, &[token]);
                self.boolean_branch(body, yes, no);
            }
            _ => {
                let value = self.expr(expression);
                let predicate = self.truth_value(value);
                self.builder.ins().brif(predicate, yes, &[], no, &[]);
            }
        }
    }

    /// The out-of-line runtime call for a primitive's fallback path (a boxed
    /// operand, or a result that overflowed the immediate). It consumes the
    /// operands exactly as the fast path's drops-omitted-on-immediates would.
    fn prim_runtime_call(&mut self, op: Prim, args: &[Value]) -> Value {
        let f = self.runtime(op.runtime_symbol(), args.len(), true);
        let call = self.builder.ins().call(f, args);
        self.builder.inst_results(call)[0]
    }

    /// The out-of-line fallback for an inspect-only primitive (`=`/`compare`)
    /// whose inline immediate fast path missed, selecting the non-consuming
    /// (borrowed) runtime variant when reference counting lent the operands —
    /// exactly the choice [`Self::prim`]'s out-of-line path makes. A type-variable
    /// operand is owned (so the consuming `fai_compare`/`fai_equal` runs and frees
    /// it), a reference-counted union/`List` operand is borrowed (the caller drops
    /// it at its last use); the immediate fast path drops nothing either way.
    fn prim_runtime_call_borrowing(&mut self, op: Prim, borrowed: bool, args: &[Value]) -> Value {
        let symbol = match op.borrowed_runtime_symbol() {
            Some(b) if borrowed => b,
            _ => op.runtime_symbol(),
        };
        let f = self.runtime(symbol, args.len(), true);
        let call = self.builder.ins().call(f, args);
        self.builder.inst_results(call)[0]
    }

    /// Emits the immediate-operand guard. When `tagbits`'s low bit is set (every
    /// operand is an immediate), `fast` runs in a fast block — it produces the
    /// result and jumps to the returned merge block, and may itself branch to the
    /// slow block for a result that overflowed the immediate. Otherwise control
    /// falls to the slow block, which runs `fallback` (the runtime call). Returns
    /// the merged result value, leaving the builder in the merge block.
    fn guard_immediate(
        &mut self,
        tagbits: Value,
        fallback: impl FnOnce(&mut Self) -> Value,
        fast: impl FnOnce(&mut Self, Block, Block),
    ) -> Value {
        let fast_b = self.builder.create_block();
        let slow_b = self.builder.create_block();
        let merge_b = self.builder.create_block();
        self.builder.append_block_param(merge_b, types::I64);

        let bit = self.builder.ins().band_imm(tagbits, 1);
        self.builder.ins().brif(bit, fast_b, &[], slow_b, &[]);

        self.builder.switch_to_block(fast_b);
        self.builder.seal_block(fast_b);
        fast(self, slow_b, merge_b);

        // `slow_b` is reached from the guard's else edge and, for an out-of-range
        // fast result, the fast block's branch — both now emitted, so it can seal.
        self.builder.switch_to_block(slow_b);
        self.builder.seal_block(slow_b);
        let res = fallback(self);
        self.builder.ins().jump(merge_b, &[res.into()]);

        self.builder.switch_to_block(merge_b);
        self.builder.seal_block(merge_b);
        self.builder.block_params(merge_b)[0]
    }

    /// Emits the bare native arithmetic/shift op on raw operands. The result stays a
    /// raw, untagged `i64` — no tag, no 63-bit fit check, no boxing — so a full
    /// 64-bit value flows on. Wrapping matches the runtime's `wrapping_*`, and
    /// Cranelift masks a dynamic shift amount modulo the 64-bit width (matching the
    /// runtime's `& 63`).
    fn raw_arith(&mut self, fop: FitsOp, xa: Value, xb: Value) -> Value {
        let r = match fop {
            FitsOp::Add => self.builder.ins().iadd(xa, xb),
            FitsOp::Sub => self.builder.ins().isub(xa, xb),
            FitsOp::Mul => self.builder.ins().imul(xa, xb),
            FitsOp::Shl => self.builder.ins().ishl(xa, xb),
            FitsOp::Shr => self.builder.ins().sshr(xa, xb),
            FitsOp::Ushr => self.builder.ins().ushr(xa, xb),
        };
        self.mark_raw(r)
    }

    /// Inlines an arithmetic or shift primitive. With **raw untagged** operands
    /// (the common case in a normal function) it is a single bare native op
    /// ([`Self::raw_arith`]) — no guard, no fit check, no boxing. Otherwise (tagged
    /// operands: a uniform leaf or a conflicting-observation local) it takes a
    /// combined immediate guard. Addition/subtraction operate directly on the
    /// tags; other operations untag, compute, and re-tag with a 63-bit fit check.
    /// `sadd_overflow(r, r)` computes `r << 1` and
    /// flags overflow exactly when `r` no longer fits the immediate — the precise
    /// `fai_box_int` boundary — so an out-of-range result falls back to the runtime,
    /// which boxes it.
    fn inline_arith(&mut self, op: Prim, args: &[CExpr], fop: FitsOp) -> Value {
        let a = self.expr(&args[0]);
        let b = self.expr(&args[1]);
        if op == Prim::IntMul && self.is_raw_int(a) && self.is_raw_int(b) {
            let scaled = match (&args[0].kind, &args[1].kind) {
                (ExprKind::Lit(Lit::Int(factor @ (3 | 5 | 9))), _) => Some((b, *factor)),
                (_, ExprKind::Lit(Lit::Int(factor @ (3 | 5 | 9)))) => Some((a, *factor)),
                _ => None,
            };
            if let Some((value, factor)) = scaled {
                // These low-word identities are exact for every signed Int and
                // expose native scaled-add addressing without repeating an operand.
                let shift = i64::from((factor - 1).trailing_zeros());
                let scaled = self.builder.ins().ishl_imm(value, shift);
                let result = self.builder.ins().iadd(value, scaled);
                return self.mark_raw(result);
            }
        }
        self.inline_arith_values(op, a, b, fop)
    }

    fn inline_arith_values(&mut self, op: Prim, a: Value, b: Value, fop: FitsOp) -> Value {
        if self.is_raw_int(a) && self.is_raw_int(b) {
            return self.raw_arith(fop, a, b);
        }
        let a = self.ensure_boxed(a);
        let b = self.ensure_boxed(b);
        let anded = self.builder.ins().band(a, b);
        self.guard_immediate(
            anded,
            |s| s.prim_runtime_call(op, &[a, b]),
            |s, slow, merge| {
                if matches!(fop, FitsOp::Add | FitsOp::Sub) {
                    // Tagged x is 2*x + 1. Removing one tag before the operation
                    // yields the tagged result directly; signed overflow is
                    // exactly the boundary requiring the full-width fallback.
                    let (tagged, overflow) = match fop {
                        FitsOp::Add => {
                            let even = s.builder.ins().iadd_imm(a, -1);
                            s.builder.ins().sadd_overflow(even, b)
                        }
                        FitsOp::Sub => {
                            let even = s.builder.ins().iadd_imm(b, -1);
                            s.builder.ins().ssub_overflow(a, even)
                        }
                        _ => unreachable!(),
                    };
                    s.builder.ins().brif(overflow, slow, &[], merge, &[tagged.into()]);
                    return;
                }
                let xa = s.untag(a);
                let xb = s.untag(b);
                let r = match fop {
                    FitsOp::Add => s.builder.ins().iadd(xa, xb),
                    FitsOp::Sub => s.builder.ins().isub(xa, xb),
                    FitsOp::Mul => s.builder.ins().imul(xa, xb),
                    FitsOp::Shl => s.builder.ins().ishl(xa, xb),
                    FitsOp::Shr => s.builder.ins().sshr(xa, xb),
                    FitsOp::Ushr => s.builder.ins().ushr(xa, xb),
                };
                let (shifted, overflow) = s.builder.ins().sadd_overflow(r, r);
                let tagged = s.builder.ins().bor_imm(shifted, 1);
                s.builder.ins().brif(overflow, slow, &[], merge, &[tagged.into()]);
            },
        )
    }

    /// Inlines integer division (`is_div`) or remainder, choosing the shape from
    /// the divisor:
    ///
    /// * A **literal** divisor is always non-negative — a negation lowers to
    ///   `0 - n`, never a negative literal — so the cases below cover every
    ///   constant. `0` keeps the out-of-line runtime call, which raises the located
    ///   division-by-zero fault (a native `sdiv`/`srem` by zero would be a raw
    ///   hardware trap with no message). A positive power of two strength-reduces
    ///   to a shift; any other in-range positive constant divides with the native
    ///   op and **no** zero guard or fit check (the divisor is statically nonzero
    ///   and never `-1`, so the result always fits). Each constant path still
    ///   guards the dividend and falls back to the runtime for a boxed (large) one.
    /// * A **variable** divisor (or a constant too large to be immediate) takes the
    ///   general path: a both-operands-immediate guard, a zero-divisor branch to
    ///   the runtime fault, and — for division — the immediate fit check.
    fn inline_divrem(&mut self, op: Prim, args: &[CExpr], is_div: bool) -> Value {
        let a = self.expr(&args[0]);
        if let ExprKind::Lit(Lit::Int(d)) = args[1].kind {
            if d == 0 {
                // A literal zero divisor always faults; keep the out-of-line call
                // so the located message is raised rather than a hardware trap.
                let b = self.expr(&args[1]);
                let a = self.ensure_boxed(a);
                let b = self.ensure_boxed(b);
                self.runtime_fault(op.runtime_symbol(), &[a, b], true);
                return self.unreachable_value();
            }
            if d >= 1 && fits_immediate(d) {
                let k = i64::from(d.trailing_zeros());
                let pow2 = d > 1 && (d & (d - 1)) == 0;
                // A literal divisor is statically nonzero and never `-1`, so a raw
                // dividend divides with no zero/`-1`/fit guards at all.
                if self.is_raw_int(a) {
                    // A mathematical nonnegative bound makes floor and signed
                    // truncation identical. Potentially wrapping arithmetic does
                    // not inherit this fact from its operands.
                    if pow2
                        && let ExprKind::Local(local) = args[0].kind
                        && self
                            .bounds
                            .bound(fai_core::bounds::Term::Zero, fai_core::bounds::Term::Int(local))
                            .is_some_and(|bound| bound <= 0)
                    {
                        let result = if is_div {
                            self.builder.ins().ushr_imm(a, k)
                        } else {
                            self.builder.ins().band_imm(a, d - 1)
                        };
                        return self.mark_raw(result);
                    }
                    return if pow2 {
                        self.raw_divrem_pow2(a, is_div, k)
                    } else {
                        let b = self.builder.ins().iconst(types::I64, d);
                        self.raw_divrem_const(a, b, is_div)
                    };
                }
                let a = self.ensure_boxed(a);
                let b = self.expr(&args[1]);
                return if pow2 {
                    self.tagged_divrem_pow2(op, a, b, is_div, k)
                } else {
                    self.tagged_divrem_const(op, a, b, is_div)
                };
            }
        }
        // Variable divisor (or a constant too large to be immediate).
        let b = self.expr(&args[1]);
        if self.is_raw_int(a) && self.is_raw_int(b) {
            return self.raw_divrem_general(op, a, b, is_div);
        }
        let a = self.ensure_boxed(a);
        let b = self.ensure_boxed(b);
        self.tagged_divrem_general(op, a, b, is_div)
    }

    /// The raw division/remainder path for a **variable** divisor: a zero-divisor
    /// branch to the runtime located fault, then a `b == -1` branch producing
    /// `0 - a` (division) or `0` (remainder) to match `wrapping_div`/`wrapping_rem`
    /// while dodging Cranelift `sdiv`/`srem`'s `i64::MIN / -1` hardware trap, else
    /// the native op. The result stays a raw `i64` — no fit check (a raw value holds
    /// the full 64-bit result).
    fn raw_divrem_general(&mut self, op: Prim, a: Value, b: Value, is_div: bool) -> Value {
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, types::I64);
        let nonzero = self.builder.create_block();
        let zero = self.builder.create_block();
        let is_zero = self.builder.ins().icmp_imm(IntCC::Equal, b, 0);
        self.builder.ins().brif(is_zero, zero, &[], nonzero, &[]);

        // Zero divisor: raise the located fault via the runtime, which needs the
        // operands in the uniform representation. The divisor is statically `0` here
        // and the runtime faults on it before using the dividend, so a plain re-tag
        // (no fit check or boxing) suffices; the call aborts, so its result is dead.
        self.builder.switch_to_block(zero);
        self.builder.seal_block(zero);
        let ta = self.tag_int(a);
        let tb = self.tag_int(b);
        self.runtime_fault(op.runtime_symbol(), &[ta, tb], true);

        self.builder.switch_to_block(nonzero);
        self.builder.seal_block(nonzero);
        let neg1 = self.builder.create_block();
        let normal = self.builder.create_block();
        let is_neg1 = self.builder.ins().icmp_imm(IntCC::Equal, b, -1);
        self.builder.ins().brif(is_neg1, neg1, &[], normal, &[]);

        self.builder.switch_to_block(neg1);
        self.builder.seal_block(neg1);
        let special = if is_div {
            // `a / -1 = -a` (wrapping: `i64::MIN / -1 = i64::MIN`).
            let zero_c = self.builder.ins().iconst(types::I64, 0);
            self.builder.ins().isub(zero_c, a)
        } else {
            // `a % -1 = 0`.
            self.builder.ins().iconst(types::I64, 0)
        };
        self.builder.ins().jump(merge, &[special.into()]);

        self.builder.switch_to_block(normal);
        self.builder.seal_block(normal);
        let r = if is_div { self.builder.ins().sdiv(a, b) } else { self.builder.ins().srem(a, b) };
        self.builder.ins().jump(merge, &[r.into()]);

        self.builder.switch_to_block(merge);
        self.builder.seal_block(merge);
        let result = self.builder.block_params(merge)[0];
        self.mark_raw(result)
    }

    /// Raw division/remainder by a constant, statically nonzero, in-range divisor
    /// that is not a power of two: a bare native op (the constant strength-reduces in
    /// the backend), result raw. The divisor is `>= 1`, so it is never `0` nor `-1`.
    fn raw_divrem_const(&mut self, a: Value, b: Value, is_div: bool) -> Value {
        let r = if is_div { self.builder.ins().sdiv(a, b) } else { self.builder.ins().srem(a, b) };
        self.mark_raw(r)
    }

    /// Raw strength-reduced division/remainder by a constant power of two `2^k`
    /// (`k >= 1`) on a raw operand, result raw. Truncation toward zero needs a bias,
    /// since an arithmetic shift floors: `bias = (x < 0) ? 2^k - 1 : 0`, so
    /// `q = (x + bias) >> k` and the remainder is `x - (q << k)`.
    fn raw_divrem_pow2(&mut self, x: Value, is_div: bool, k: i64) -> Value {
        let sign = self.builder.ins().sshr_imm(x, 63);
        let bias = self.builder.ins().ushr_imm(sign, 64 - k);
        let adj = self.builder.ins().iadd(x, bias);
        let q = self.builder.ins().sshr_imm(adj, k);
        let r = if is_div {
            q
        } else {
            let qk = self.builder.ins().ishl_imm(q, k);
            self.builder.ins().isub(x, qk)
        };
        if !is_div {
            self.remainder_masks.insert(r, (x, (1i64 << k) - 1));
        }
        self.mark_raw(r)
    }

    /// The tagged general division/remainder path (a variable divisor with tagged
    /// operands — a combined function or a conflicting-observation local): a
    /// both-operands-immediate guard, then a zero-divisor branch to the runtime
    /// fault, the native `sdiv`/`srem`, and — for division — the immediate fit
    /// check. A boxed operand or a zero divisor takes the runtime fallback, which
    /// consumes both operands and raises the located fault on zero.
    fn tagged_divrem_general(&mut self, op: Prim, a: Value, b: Value, is_div: bool) -> Value {
        let anded = self.builder.ins().band(a, b);
        self.guard_immediate(
            anded,
            |s| s.prim_runtime_call(op, &[a, b]),
            |s, slow, merge| {
                let xa = s.untag(a);
                let xb = s.untag(b);
                // Cranelift's sdiv/srem trap on a zero divisor, so the native op
                // must not see one: a zero divisor branches to the runtime call,
                // which raises the located division-by-zero fault.
                let nonzero = s.builder.create_block();
                let zero = s.builder.create_block();
                let is_zero = s.builder.ins().icmp_imm(IntCC::Equal, xb, 0);
                s.builder.ins().brif(is_zero, zero, &[], nonzero, &[]);
                s.builder.switch_to_block(zero);
                s.builder.seal_block(zero);
                s.runtime_fault(op.runtime_symbol(), &[a, b], true);
                s.builder.switch_to_block(nonzero);
                s.builder.seal_block(nonzero);
                if is_div {
                    let r = s.builder.ins().sdiv(xa, xb);
                    // Immediate operands cannot reach sdiv's own INT_MIN/-1 overflow
                    // trap, but `(-2^62) / -1 = 2^62` overflows the immediate; the
                    // fit check routes that lone case to the fallback, which boxes it.
                    let (shifted, overflow) = s.builder.ins().sadd_overflow(r, r);
                    let tagged = s.builder.ins().bor_imm(shifted, 1);
                    s.builder.ins().brif(overflow, slow, &[], merge, &[tagged.into()]);
                } else {
                    let r = s.builder.ins().srem(xa, xb);
                    // `|a % b| < |b| <= 2^62`, so a remainder always fits; no check.
                    let tagged = s.tag_int(r);
                    s.builder.ins().jump(merge, &[tagged.into()]);
                }
            },
        )
    }

    /// Tagged division/remainder by a constant, statically nonzero, in-range divisor
    /// that is not a power of two (the tagged peer of [`Self::raw_divrem_const`]). A
    /// literal divisor is non-negative, so it is never `0` (handled in
    /// [`Self::inline_divrem`]) nor `-1`: with `|d| >= 1` the quotient and remainder
    /// always fit the immediate, so neither the zero guard nor the fit check is
    /// needed. Only the dividend is guarded; a boxed dividend falls back to the
    /// runtime.
    fn tagged_divrem_const(&mut self, op: Prim, a: Value, b: Value, is_div: bool) -> Value {
        self.guard_immediate(
            a,
            |s| s.prim_runtime_call(op, &[a, b]),
            |s, _slow, merge| {
                let xa = s.untag(a);
                // The divisor is a constant, so `sdiv`/`srem` strength-reduce in the
                // backend (e.g. a division by 3 becomes a multiply).
                let xb = s.untag(b);
                let r = if is_div {
                    s.builder.ins().sdiv(xa, xb)
                } else {
                    s.builder.ins().srem(xa, xb)
                };
                let tagged = s.tag_int(r);
                s.builder.ins().jump(merge, &[tagged.into()]);
            },
        )
    }

    /// Tagged strength-reduced division/remainder by a constant power of two `2^k`
    /// (`k >= 1`) (the tagged peer of [`Self::raw_divrem_pow2`]): no zero or overflow
    /// guard. Only the dividend is guarded; a boxed dividend falls back to the
    /// runtime.
    fn tagged_divrem_pow2(&mut self, op: Prim, a: Value, b: Value, is_div: bool, k: i64) -> Value {
        self.guard_immediate(
            a,
            |s| s.prim_runtime_call(op, &[a, b]),
            |s, _slow, merge| {
                let x = s.untag(a);
                let sign = s.builder.ins().sshr_imm(x, 63);
                let bias = s.builder.ins().ushr_imm(sign, 64 - k);
                let adj = s.builder.ins().iadd(x, bias);
                let q = s.builder.ins().sshr_imm(adj, k);
                let r = if is_div {
                    q
                } else {
                    let qk = s.builder.ins().ishl_imm(q, k);
                    s.builder.ins().isub(x, qk)
                };
                let tagged = s.tag_int(r);
                s.builder.ins().jump(merge, &[tagged.into()]);
            },
        )
    }

    /// Inlines a bitwise `and`/`or`/`xor`: untag, native op, re-tag. The result of
    /// two immediates always fits the immediate (the operands' top two bits agree,
    /// so the result's do too), so no fit check is needed; a boxed operand falls
    /// back to the runtime.
    fn inline_bitwise(&mut self, op: Prim, args: &[CExpr], bop: BitOp) -> Value {
        let a = self.expr(&args[0]);
        let b = self.expr(&args[1]);
        if self.is_raw_int(a) && self.is_raw_int(b) {
            let r = match bop {
                BitOp::And => self.builder.ins().band(a, b),
                BitOp::Or => self.builder.ins().bor(a, b),
                BitOp::Xor => self.builder.ins().bxor(a, b),
            };
            return self.mark_raw(r);
        }
        let a = self.ensure_boxed(a);
        let b = self.ensure_boxed(b);
        let anded = self.builder.ins().band(a, b);
        self.guard_immediate(
            anded,
            |s| s.prim_runtime_call(op, &[a, b]),
            |s, _slow, merge| {
                let xa = s.untag(a);
                let xb = s.untag(b);
                let r = match bop {
                    BitOp::And => s.builder.ins().band(xa, xb),
                    BitOp::Or => s.builder.ins().bor(xa, xb),
                    BitOp::Xor => s.builder.ins().bxor(xa, xb),
                };
                let tagged = s.tag_int(r);
                s.builder.ins().jump(merge, &[tagged.into()]);
            },
        )
    }

    /// Inlines bitwise `complement` (unary): untag, `bnot`, re-tag. `!x` of a
    /// 63-bit value is again 63-bit, so no fit check is needed; a boxed operand
    /// falls back to the runtime.
    fn inline_complement(&mut self, op: Prim, args: &[CExpr]) -> Value {
        let a = self.expr(&args[0]);
        if self.is_raw_int(a) {
            let r = self.builder.ins().bnot(a);
            return self.mark_raw(r);
        }
        let a = self.ensure_boxed(a);
        self.guard_immediate(
            a,
            |s| s.prim_runtime_call(op, &[a]),
            |s, _slow, merge| {
                let xa = s.untag(a);
                let r = s.builder.ins().bnot(xa);
                let tagged = s.tag_int(r);
                s.builder.ins().jump(merge, &[tagged.into()]);
            },
        )
    }

    /// Inlines an integer comparison: with raw operands a bare native `icmp` and a
    /// tagged `Bool`; otherwise the tagged guarded path (untag, `icmp`, tag).
    fn inline_cmp(&mut self, op: Prim, args: &[CExpr], cc: IntCC) -> Value {
        let a = self.expr(&args[0]);
        let b = self.expr(&args[1]);
        if self.is_raw_int(a) && self.is_raw_int(b) {
            let c = self.builder.ins().icmp(cc, a, b);
            return self.tag_bool(c);
        }
        let a = self.ensure_boxed(a);
        let b = self.ensure_boxed(b);
        let anded = self.builder.ins().band(a, b);
        self.guard_immediate(
            anded,
            |s| s.prim_runtime_call(op, &[a, b]),
            |s, _slow, merge| {
                let xa = s.untag(a);
                let xb = s.untag(b);
                let c = s.builder.ins().icmp(cc, xa, xb);
                let tagged = s.tag_bool(c);
                s.builder.ins().jump(merge, &[tagged.into()]);
            },
        )
    }

    /// Inlines boolean `not`. Its operand is always an immediate `Bool`
    /// (`false` = `1`, `true` = `3`), so flipping the value bit is `x ^ 2`; no
    /// guard or fallback is needed.
    fn inline_not(&mut self, args: &[CExpr]) -> Value {
        let b = self.expr(&args[0]);
        let value = self.builder.func.dfg.resolve_aliases(b);
        if let Some(&predicate) = self.bool_predicates.get(&value) {
            let negated = self.builder.ins().bxor_imm(predicate, 1);
            return self.tag_bool(negated);
        }
        self.builder.ins().bxor_imm(b, 2)
    }

    /// Inlines structural equality when the operands are immediate-representable.
    /// `Bool`/`Char`/`Unit` are never boxed, so a bare `icmp eq` suffices (the
    /// injective immediate tag makes word equality value equality). `Int` adds the
    /// immediate guard and the `fai_equal` fallback — a small immediate `Int` is
    /// never equal to a boxed (overflowed) one, so the fallback's mixed case is
    /// already correct. A [`is_maybe_immediate_ty`] operand (a type variable, or a
    /// possibly-nullary union/`List`/empty record) takes the same immediate guard
    /// over the structural fallback, so a generic `=` whose runtime value is an
    /// immediate (the common case) avoids the call. A short literal String
    /// needs a length test and at most two payload loads.
    fn inline_eq(&mut self, op: Prim, args: &[CExpr]) -> Option<Value> {
        let oty = &args[0].ty;
        if matches!(oty, Ty::Con(Con::String)) {
            let left = self.expr_boxed(&args[0]);
            let right = self.expr_boxed(&args[1]);
            return Some(self.literal_string_eq(left, right).unwrap_or_else(|| {
                self.prim_runtime_call_borrowing(op, op.borrows_operand(oty), &[left, right])
            }));
        }
        if is_immediate_ty(oty) {
            let a = self.expr(&args[0]);
            let b = self.expr(&args[1]);
            let c = self.builder.ins().icmp(IntCC::Equal, a, b);
            Some(self.tag_bool(c))
        } else if matches!(oty, Ty::Con(Con::Int)) {
            let a = self.expr(&args[0]);
            let b = self.expr(&args[1]);
            // Raw operands: a bare `icmp eq` (raw word equality is value equality).
            if self.is_raw_int(a) && self.is_raw_int(b) {
                if let Some(result) = self
                    .remainder_is_zero(a, &args[1])
                    .or_else(|| self.remainder_is_zero(b, &args[0]))
                {
                    return Some(result);
                }
                if let [
                    CExpr { kind: ExprKind::Local(left), .. },
                    CExpr { kind: ExprKind::Local(right), .. },
                ] = args
                    && let Some((predicate, variable)) = self
                        .loop_ctx
                        .as_ref()
                        .and_then(|ctx| {
                            ctx.affine.iter().find(|(predicate, _)| {
                                (*left == predicate.difference && *right == predicate.counter)
                                    || (*right == predicate.difference
                                        && *left == predicate.counter)
                            })
                        })
                        .copied()
                {
                    let operand = self.use_var(predicate.operand);
                    let bound = self.builder.use_var(variable);
                    let equal = self.builder.ins().icmp(IntCC::Equal, operand, bound);
                    return Some(self.tag_bool(equal));
                }
                if let Some(result) =
                    self.tag_bit_equal(a, &args[1]).or_else(|| self.tag_bit_equal(b, &args[0]))
                {
                    return Some(result);
                }
                let c = self.builder.ins().icmp(IntCC::Equal, a, b);
                return Some(self.tag_bool(c));
            }
            let a = self.ensure_boxed(a);
            let b = self.ensure_boxed(b);
            let anded = self.builder.ins().band(a, b);
            Some(self.guard_immediate(
                anded,
                |s| s.prim_runtime_call(op, &[a, b]),
                |s, _slow, merge| {
                    let c = s.builder.ins().icmp(IntCC::Equal, a, b);
                    let tagged = s.tag_bool(c);
                    s.builder.ins().jump(merge, &[tagged.into()]);
                },
            ))
        } else if matches!(oty, Ty::Con(Con::Float)) {
            // Unboxed operands: compare raw IEEE-754 bits, exactly matching the
            // runtime's boxed-`Float` equality (so `NaN <> NaN` and `+0.0 <> -0.0`).
            let a = self.expr(&args[0]);
            let b = self.expr(&args[1]);
            let ab = self.f64_to_i64(a);
            let bb = self.f64_to_i64(b);
            let c = self.builder.ins().icmp(IntCC::Equal, ab, bb);
            Some(self.tag_bool(c))
        } else if is_maybe_immediate_ty(oty) {
            // A type-variable (or possibly-nullary union/`List`/empty-record)
            // operand may be an immediate at runtime. Guard on both being
            // immediate — then word equality is value equality (the tag is
            // injective), inline — and otherwise fall back to the structural
            // runtime call, which a small immediate can never equal a boxed value
            // through, so the mixed case is already correct. The fallback honours
            // the borrow decision reference counting made for this operand type.
            let a = self.expr(&args[0]);
            let b = self.expr(&args[1]);
            // A niche `Option` operand cannot be compared on its wrapper-free
            // encoding against a *standard* one of the same type (a niche `Some`
            // is the payload; a standard `Some` is a wrapper cell), and the two
            // representations both occur for one type (e.g. a niche local vs a
            // generic combinator's standard result). Convert both operands to
            // standard temporaries and compare those (consuming them).
            if self.niche_of(a).is_some() || self.niche_of(b).is_some() {
                let a2 = self.comparison_std_operand(a);
                let b2 = self.comparison_std_operand(b);
                return Some(self.prim_runtime_call(op, &[a2, b2]));
            }
            let anded = self.builder.ins().band(a, b);
            let borrowed = op.borrows_operand(oty);
            Some(self.guard_immediate(
                anded,
                move |s| s.prim_runtime_call_borrowing(op, borrowed, &[a, b]),
                |s, _slow, merge| {
                    let c = s.builder.ins().icmp(IntCC::Equal, a, b);
                    let tagged = s.tag_bool(c);
                    s.builder.ins().jump(merge, &[tagged.into()]);
                },
            ))
        } else {
            // A fixed-shape tuple/record of immediate/`Int` (and boxed) fields:
            // compare field-wise inline instead of one structural `fai_equal` over
            // the boxed aggregate. A direct-`Float`-bearing shape is not eligible
            // and keeps the runtime call.
            inline_aggregate_fields(oty, AGG_FIELD_CAP)
                .map(|fields| self.inline_aggregate_eq(args, &fields))
        }
    }

    /// Tests the SSA word that produced a logical tag, never a later binding of
    /// its source local. A released owner needs no dereference for its tag bit.
    fn tag_bit_equal(&mut self, tag: Value, other: &CExpr) -> Option<Value> {
        let ExprKind::Lit(Lit::Int(expected)) = other.kind else { return None };
        let tag = self.builder.func.dfg.resolve_aliases(tag);
        let (word, boxed, immediate) = self.tag_bit_values.get(&tag).copied()?;
        let condition = if expected == i64::from(boxed) {
            IntCC::Equal
        } else if expected == i64::from(immediate) {
            IntCC::NotEqual
        } else {
            return Some(self.builder.ins().iconst(types::I64, 1));
        };
        let bit = self.builder.ins().band_imm(word, 1);
        let test = self.builder.ins().icmp_imm(condition, bit, 0);
        Some(self.tag_bool(test))
    }

    /// Divisibility by a power of two is independent of the signed remainder's
    /// truncation rule. Other observations still use the original remainder.
    fn remainder_is_zero(&mut self, remainder: Value, other: &CExpr) -> Option<Value> {
        if !matches!(other.kind, ExprKind::Lit(Lit::Int(0))) {
            return None;
        }
        let remainder = self.builder.func.dfg.resolve_aliases(remainder);
        let (dividend, mask) = self.remainder_masks.get(&remainder).copied()?;
        let low = self.builder.ins().band_imm(dividend, mask);
        let predicate = self.builder.ins().icmp_imm(IntCC::Equal, low, 0);
        Some(self.tag_bool(predicate))
    }

    /// Inlines structural ordering when the operands are immediate-representable,
    /// producing the same `-1`/`0`/`1` as `fai_compare`. `Bool`/`Char`/`Unit`
    /// compare bare; `Int` adds the guard and the `fai_compare` fallback; a
    /// [`is_maybe_immediate_ty`] operand (a type variable, or a possibly-nullary
    /// union/`List`/empty record) takes the same guard over the structural
    /// fallback, so a generic `<`/`>`/`compare` whose runtime value is an immediate
    /// avoids the call. The always-boxed types keep the out-of-line structural
    /// path.
    fn inline_compare(&mut self, op: Prim, args: &[CExpr]) -> Option<Value> {
        let oty = &args[0].ty;
        if is_immediate_ty(oty) {
            // `Bool`/`Char`/`Unit` operands are tagged immediates; untag to raw and
            // produce the raw `-1`/`0`/`1` (this branch never runs in an erased
            // combined function, whose operand types are not immediate).
            let a = self.expr(&args[0]);
            let b = self.expr(&args[1]);
            let xa = self.untag(a);
            let xb = self.untag(b);
            Some(self.compare_three_way_raw(xa, xb))
        } else if matches!(oty, Ty::Con(Con::Int)) {
            let a = self.expr(&args[0]);
            let b = self.expr(&args[1]);
            // Raw operands: the raw `-1`/`0`/`1` from a bare two-comparison form.
            if self.is_raw_int(a) && self.is_raw_int(b) {
                return Some(self.compare_three_way_raw(a, b));
            }
            let a = self.ensure_boxed(a);
            let b = self.ensure_boxed(b);
            let anded = self.builder.ins().band(a, b);
            Some(self.guard_immediate(
                anded,
                |s| s.prim_runtime_call(op, &[a, b]),
                |s, _slow, merge| {
                    let tagged = s.compare_three_way(a, b);
                    s.builder.ins().jump(merge, &[tagged.into()]);
                },
            ))
        } else if matches!(oty, Ty::Con(Con::Float)) {
            // Unboxed operands: the runtime's no-alloc total-order comparison on
            // the raw bits (matches `fai_compare`'s boxed-`Float` `total_cmp`).
            let a = self.expr(&args[0]);
            let b = self.expr(&args[1]);
            let ab = self.f64_to_i64(a);
            let bb = self.f64_to_i64(b);
            let f = self.runtime("fai_float_compare_bits", 2, true);
            let call = self.builder.ins().call(f, &[ab, bb]);
            Some(self.builder.inst_results(call)[0])
        } else if is_maybe_immediate_ty(oty) {
            // A type-variable (or possibly-nullary union/`List`/empty-record)
            // operand may be an immediate at runtime. Guard on both being
            // immediate — then the ordering is the raw payload compare (matching
            // the runtime's immediate fast path `(a >> 1).cmp(b >> 1)`), inline —
            // and otherwise fall back to the structural runtime call. The fallback
            // honours the borrow decision reference counting made for this operand
            // type (a type variable owned, a reference-counted union/`List`
            // borrowed); the immediate fast arm drops nothing either way.
            let a = self.expr(&args[0]);
            let b = self.expr(&args[1]);
            // A niche `Option` operand is compared by converting each operand to a
            // standard temporary (consuming them): a niche value and a standard one
            // of the same type (e.g. a niche local vs a generic combinator's
            // standard result) have incomparable encodings, and Scheme A's `None`=`1`
            // is in any case indistinguishable from a tuple's tag.
            if self.niche_of(a).is_some() || self.niche_of(b).is_some() {
                let a2 = self.comparison_std_operand(a);
                let b2 = self.comparison_std_operand(b);
                return Some(self.prim_runtime_call(op, &[a2, b2]));
            }
            let anded = self.builder.ins().band(a, b);
            let borrowed = op.borrows_operand(oty);
            Some(self.guard_immediate(
                anded,
                move |s| s.prim_runtime_call_borrowing(op, borrowed, &[a, b]),
                |s, _slow, merge| {
                    let tagged = s.compare_three_way(a, b);
                    s.builder.ins().jump(merge, &[tagged.into()]);
                },
            ))
        } else {
            // A fixed-shape tuple/record of immediate/`Int` (and boxed) fields:
            // compare lexicographically inline instead of one structural
            // `fai_compare` over the boxed aggregate. A direct-`Float`-bearing shape
            // is not eligible and keeps the runtime call.
            inline_aggregate_fields(oty, AGG_FIELD_CAP)
                .map(|fields| self.inline_aggregate_compare(args, &fields))
        }
    }

    /// Inlines the structural hash when the operand is immediate-representable,
    /// producing the same non-negative `Int` as `fai_hash`: the
    /// splitmix64 finalizer of the value's payload, masked to 62 bits.
    /// `Bool`/`Char`/`Unit` untag to their payload and mix it bare; `Int` adds the
    /// immediate guard and the `fai_hash` fallback (a boxed/overflowed `Int` hashes
    /// its full 64-bit value out of line); a scalar `Float` mixes its raw bits
    /// (matching the runtime's boxed-`Float` hash); a [`is_maybe_immediate_ty`]
    /// operand (a type variable, or a possibly-nullary union/`List`/empty record)
    /// takes the same guard over the structural fallback, so a generic `hash` whose
    /// runtime value is an immediate (the common case — `Int` keys in a generic
    /// `HashDict`) avoids the call. The always-boxed types keep the out-of-line
    /// structural path. Results stay raw across the merge: the runtime guarantees
    /// a nonnegative 62-bit immediate, so its result needs only an untag operation.
    fn inline_hash(&mut self, op: Prim, args: &[CExpr]) -> Option<Value> {
        let oty = &args[0].ty;
        if is_immediate_ty(oty) {
            // `Bool`/`Char`/`Unit`: untag to the raw payload (matching the
            // runtime's immediate `(v >> 1)`) and mix it; the result is a raw
            // non-negative `Int`.
            let a = self.expr(&args[0]);
            let xa = self.untag(a);
            let p = self.hash_payload_raw(xa);
            Some(self.mark_raw(p))
        } else if matches!(oty, Ty::Con(Con::Int)) {
            let a = self.expr(&args[0]);
            // A raw operand is already the logical payload; mix it directly.
            if self.is_raw_int(a) {
                let p = self.hash_payload_raw(a);
                return Some(self.mark_raw(p));
            }
            // A tagged immediate inlines (untag, mix); a boxed (overflowed)
            // `Int` falls back to the consuming `fai_hash`, which hashes its full
            // 64-bit value and frees it.
            let a = self.ensure_boxed(a);
            let result = self.guard_immediate(
                a,
                |s| {
                    let tagged = s.prim_runtime_call(op, &[a]);
                    s.untag(tagged)
                },
                |s, _slow, merge| {
                    let xa = s.untag(a);
                    let p = s.hash_payload_raw(xa);
                    s.builder.ins().jump(merge, &[p.into()]);
                },
            );
            Some(self.mark_raw(result))
        } else if matches!(oty, Ty::Con(Con::Float)) {
            // Unboxed operand: reinterpret the `f64` bits as `i64` and mix them,
            // matching the runtime's boxed-`Float` hash (`mix64` of the raw bits),
            // so a `Float` hashes identically whether unboxed here or boxed at the
            // runtime fallback.
            let a = self.expr(&args[0]);
            let bits = self.f64_to_i64(a);
            let p = self.hash_payload_raw(bits);
            Some(self.mark_raw(p))
        } else if is_maybe_immediate_ty(oty) {
            let a = self.expr(&args[0]);
            // A niche `Option` operand must be hashed in its *standard* form: a key
            // stored in a uniform slot (an `Array` slot) is standardized, so
            // hashing the bare niche payload (`Some x` is the payload `x`) would
            // land in a different bucket and never be found. Convert an owned
            // standard temporary and hash that (consuming it), leaving the borrowed
            // operand for its binder to drop — mirroring [`Self::inline_compare`].
            if self.niche_of(a).is_some() {
                let a2 = self.comparison_std_operand(a);
                let tagged = self.prim_runtime_call(op, &[a2]);
                let raw = self.untag(tagged);
                return Some(self.mark_raw(raw));
            }
            // Guard on the operand being an immediate — then mix its untagged
            // payload inline — and otherwise fall back to the structural runtime
            // call, honouring the borrow decision reference counting made for this
            // operand type (a type variable owned, a reference-counted union/`List`
            // borrowed); the immediate fast arm drops nothing either way.
            let borrowed = op.borrows_operand(oty);
            let result = self.guard_immediate(
                a,
                move |s| {
                    let tagged = s.prim_runtime_call_borrowing(op, borrowed, &[a]);
                    s.untag(tagged)
                },
                |s, _slow, merge| {
                    let xa = s.untag(a);
                    let p = s.hash_payload_raw(xa);
                    s.builder.ins().jump(merge, &[p.into()]);
                },
            );
            Some(self.mark_raw(result))
        } else {
            let a = self.expr_boxed(&args[0]);
            let tagged = self.prim_runtime_call_borrowing(op, op.borrows_operand(oty), &[a]);
            let raw = self.untag(tagged);
            Some(self.mark_raw(raw))
        }
    }

    /// Produces an **owned** standard-`Option` temporary for `v` to feed a
    /// consuming structural comparison or hash, leaving the (borrowed) operand `v`
    /// untouched: a niche value's payload is duplicated into a fresh `Some` cell
    /// (or `None` passes through), a standard value is duplicated. The consumer
    /// then drops the temporary; the operand's owner drops `v` at its last use.
    fn comparison_std_operand(&mut self, v: Value) -> Value {
        let owned = self.call1("fai_dup", v);
        match self.niche_of(v) {
            Some(k) => self.niche_to_std(owned, k),
            None => owned,
        }
    }

    /// Computes structural ordering of two immediate operands as a tagged
    /// `-1`/`0`/`1`: `(a > b) - (a < b)`, matching the runtime's
    /// `(a >> 1).cmp(b >> 1)`. The two-comparison form cannot overflow (unlike a
    /// direct subtraction), so the result always fits the immediate.
    fn compare_three_way(&mut self, a: Value, b: Value) -> Value {
        let xa = self.untag(a);
        let xb = self.untag(b);
        let gt = self.builder.ins().icmp(IntCC::SignedGreaterThan, xa, xb);
        let lt = self.builder.ins().icmp(IntCC::SignedLessThan, xa, xb);
        let gtw = self.builder.ins().uextend(types::I64, gt);
        let ltw = self.builder.ins().uextend(types::I64, lt);
        let cmp = self.builder.ins().isub(gtw, ltw);
        self.tag_int(cmp)
    }

    /// As [`Self::compare_three_way`] but on raw operands, producing the raw
    /// `-1`/`0`/`1`: `(a > b) - (a < b)`. The two-comparison form cannot overflow.
    fn compare_three_way_raw(&mut self, xa: Value, xb: Value) -> Value {
        let gt = self.builder.ins().icmp(IntCC::SignedGreaterThan, xa, xb);
        let lt = self.builder.ins().icmp(IntCC::SignedLessThan, xa, xb);
        let gtw = self.builder.ins().uextend(types::I64, gt);
        let ltw = self.builder.ins().uextend(types::I64, lt);
        let cmp = self.builder.ins().isub(gtw, ltw);
        self.mark_raw(cmp)
    }

    /// The splitmix64 avalanche finalizer, emitted inline and **bit-identical** to
    /// the runtime's `mix64` (`crates/fai-runtime/src/lib.rs`) so the inline and
    /// out-of-line hash paths agree (`hash` over an immediate must equal `fai_hash`
    /// over the same boxed value). Operates on the raw 64-bit payload; the shifts
    /// are logical (the runtime mixes a `u64`) and the multiplies wrap.
    fn mix64(&mut self, z: Value) -> Value {
        // z = (z ^ (z >> 30)) * 0xBF58_476D_1CE4_E5B9
        let s = self.builder.ins().ushr_imm(z, 30);
        let z = self.builder.ins().bxor(z, s);
        let c1 = self.builder.ins().iconst(types::I64, 0xBF58_476D_1CE4_E5B9u64 as i64);
        let z = self.builder.ins().imul(z, c1);
        // z = (z ^ (z >> 27)) * 0x94D0_49BB_1331_11EB
        let s = self.builder.ins().ushr_imm(z, 27);
        let z = self.builder.ins().bxor(z, s);
        let c2 = self.builder.ins().iconst(types::I64, 0x94D0_49BB_1331_11EBu64 as i64);
        let z = self.builder.ins().imul(z, c2);
        // z ^ (z >> 31)
        let s = self.builder.ins().ushr_imm(z, 31);
        self.builder.ins().bxor(z, s)
    }

    /// `mix64(payload)` masked to 62 bits — the raw, non-negative hash an immediate
    /// operand produces, matching the runtime's `hash_to_imm(mix64(payload))`
    /// before the immediate tag. The mask keeps the result inside the 63-bit
    /// immediate range (so a subsequent `tag_int` never overflows) and
    /// non-negative (so a container can mask/modulo it directly).
    fn hash_payload_raw(&mut self, payload: Value) -> Value {
        let h = self.mix64(payload);
        self.builder.ins().band_imm(h, 0x3FFF_FFFF_FFFF_FFFF)
    }

    /// Loads field `i`'s uniform slot word from data cell `cell`, borrowing the
    /// cell (no reference-count change; its owner releases it at its last use).
    fn agg_field_word(&mut self, cell: Value, i: usize) -> Value {
        let address = self.field_slot_addr(cell, FieldIndex::Const(i as u32));
        self.builder.ins().load(types::I64, MemFlags::trusted(), address, 0)
    }

    /// Inlines `=` on a fixed-shape aggregate as a short-circuiting conjunction of
    /// per-field comparisons in heap-layout order (matching `fai_equal`). The cells
    /// are borrowed (loads only); a field that is unequal yields `false`
    /// immediately. Yields a tagged `Bool`.
    fn inline_aggregate_eq(&mut self, args: &[CExpr], fields: &[AggField]) -> Value {
        let a = self.data_base(&args[0]);
        let b = self.data_base(&args[1]);
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, types::I64);
        // The immediate `Bool` `false` is `(0 << 1) | 1`.
        let false_tag = self.builder.ins().iconst(types::I64, 1);
        let last = fields.len() - 1;
        for (i, kind) in fields.iter().enumerate() {
            let ai = self.agg_field_word(a, i);
            let bi = self.agg_field_word(b, i);
            let eq = self.agg_field_eq(*kind, ai, bi);
            if i == last {
                self.builder.ins().jump(merge, &[eq.into()]);
            } else {
                let cont = self.builder.create_block();
                // `true` iff the value bit (mask 2) is set (`true` = 3, `false` = 1).
                let is_true = self.builder.ins().band_imm(eq, 2);
                self.builder.ins().brif(is_true, cont, &[], merge, &[false_tag.into()]);
                self.builder.switch_to_block(cont);
                self.builder.seal_block(cont);
            }
        }
        self.builder.switch_to_block(merge);
        self.builder.seal_block(merge);
        self.builder.block_params(merge)[0]
    }

    /// The per-field equality of [`Self::inline_aggregate_eq`], yielding a tagged
    /// `Bool`: an immediate field is a bare word compare; an `Int` field guards on
    /// the immediate fast path with a borrowed `fai_equal_borrowed` fallback; any
    /// other boxed field compares through `fai_equal_borrowed`. Field words are
    /// borrowed from the cell, so every fallback is the non-consuming variant.
    fn agg_field_eq(&mut self, kind: AggField, a: Value, b: Value) -> Value {
        match kind {
            AggField::Immediate => {
                let c = self.builder.ins().icmp(IntCC::Equal, a, b);
                self.tag_bool(c)
            }
            AggField::Int => {
                let anded = self.builder.ins().band(a, b);
                self.guard_immediate(
                    anded,
                    |s| s.prim_runtime_call_borrowing(Prim::Eq, true, &[a, b]),
                    |s, _slow, merge| {
                        let c = s.builder.ins().icmp(IntCC::Equal, a, b);
                        let tagged = s.tag_bool(c);
                        s.builder.ins().jump(merge, &[tagged.into()]);
                    },
                )
            }
            AggField::Boxed => self.prim_runtime_call_borrowing(Prim::Eq, true, &[a, b]),
        }
    }

    /// Inlines structural `compare` on a fixed-shape aggregate as a short-circuiting
    /// lexicographic field comparison in heap-layout order (matching `fai_compare`):
    /// the first non-equal field decides, else `0`. The cells are borrowed. Yields a
    /// tagged `Int` (`-1`/`0`/`1`).
    fn inline_aggregate_compare(&mut self, args: &[CExpr], fields: &[AggField]) -> Value {
        let a = self.data_base(&args[0]);
        let b = self.data_base(&args[1]);
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, types::I64);
        // The immediate `Int` `0` (an equal field) is `(0 << 1) | 1`.
        let eq_tag = self.builder.ins().iconst(types::I64, 1);
        let last = fields.len() - 1;
        for (i, kind) in fields.iter().enumerate() {
            let ai = self.agg_field_word(a, i);
            let bi = self.agg_field_word(b, i);
            let cmp = self.agg_field_compare(*kind, ai, bi);
            if i == last {
                self.builder.ins().jump(merge, &[cmp.into()]);
            } else {
                let cont = self.builder.create_block();
                let is_eq = self.builder.ins().icmp(IntCC::Equal, cmp, eq_tag);
                self.builder.ins().brif(is_eq, cont, &[], merge, &[cmp.into()]);
                self.builder.switch_to_block(cont);
                self.builder.seal_block(cont);
            }
        }
        self.builder.switch_to_block(merge);
        self.builder.seal_block(merge);
        self.builder.block_params(merge)[0]
    }

    /// The per-field ordering of [`Self::inline_aggregate_compare`], yielding a
    /// tagged `-1`/`0`/`1`: an immediate or `Int` field uses the inline three-way
    /// compare (the `Int` field guarding on the immediate fast path with a borrowed
    /// `fai_compare_borrowed` fallback); any other boxed field compares through
    /// `fai_compare_borrowed`. Field words are borrowed, so fallbacks do not consume.
    fn agg_field_compare(&mut self, kind: AggField, a: Value, b: Value) -> Value {
        match kind {
            AggField::Immediate => self.compare_three_way(a, b),
            AggField::Int => {
                let anded = self.builder.ins().band(a, b);
                self.guard_immediate(
                    anded,
                    |s| s.prim_runtime_call_borrowing(Prim::Compare, true, &[a, b]),
                    |s, _slow, merge| {
                        let tagged = s.compare_three_way(a, b);
                        s.builder.ins().jump(merge, &[tagged.into()]);
                    },
                )
            }
            AggField::Boxed => self.prim_runtime_call_borrowing(Prim::Compare, true, &[a, b]),
        }
    }

    fn application(
        &mut self,
        func: &CExpr,
        args: &[CExpr],
        reuse: &[Option<LocalId>],
        alloc: ClosureAlloc,
        result_ty: &Ty,
    ) -> Value {
        self.unique_float_cells.clear();
        // A saturated application of a known top-level function calls its code
        // symbol directly, passing the value arguments in registers per the callee's
        // ABI, skipping `apply_n` and the static closure. (Top-level functions
        // capture nothing, so the environment is a null pointer.) An
        // over-application direct-calls the saturated prefix and `apply_n`s the rest.
        if let ExprKind::Global(def) = func.kind {
            let arity = (self.arity_of)(def);
            if arity > 0 && args.len() >= arity {
                // A forwarded saturated call targets the callee's token-taking
                // `{base}__reuse` entry, passing the reuse tokens in leading
                // registers. Reuse is set only at exactly-saturated direct calls.
                if !reuse.is_empty() && args.len() == arity {
                    return self.direct_reuse_application(def, args, reuse, result_ty);
                }
                // A spread-returning callee reached as a value (rather than bound by
                // a `LetMany`): the result aggregate crosses into a uniform position,
                // so reassemble its components into a boxed cell.
                if args.len() == arity && (self.signature_of)(def).spread_return().is_some() {
                    let comps = self.spread_call_parts(def, args);
                    if let Some(widths) = (self.signature_of)(def).tagged_result() {
                        return box_tagged_result(self.module, &mut self.builder, widths, &comps);
                    }
                    return self.box_components(&comps);
                }
                return if args.len() == arity {
                    self.direct_application(def, args, result_ty)
                } else {
                    self.over_application(def, arity, args, result_ty)
                };
            }
            // An under-application of a known function builds a partial application.
            // When escape analysis proved it does not outlive the frame, build that
            // cell on the stack instead of the heap.
            if arity > 0 && args.len() < arity && matches!(alloc, ClosureAlloc::Stack) {
                return self.stack_pap(def, args);
            }
        }
        // A saturated application of a local bound to a known `MakeClosure` is a
        // direct call to that lifted function — its environment read from the
        // closure cell, the closure consumed afterward exactly as `apply_n` would —
        // skipping the runtime dispatch (descriptor/arity checks, indirect code).
        if let ExprKind::Local(f) = func.kind
            && let Some(&fnid) = self.closure_locals.get(&f.index())
            && args.len() == self.lowered.fns[fnid.index()].params.len()
        {
            return self.direct_closure_call(f, fnid, args, result_ty);
        }
        // Otherwise route through `apply_n`, whose slots are uniform `i64`: float
        // and raw-int arguments are boxed/tagged in, and a `Float`/`Int` result comes
        // back boxed/tagged and owned, unboxed to its raw representation.
        let callee = self.expr(func);
        let vals: Vec<Value> = args.iter().map(|a| self.expr_boxed(a)).collect();
        // The value form of a known function is its permanent uniform
        // closure. A partial application with a permanent prefix can be
        // stored beside it. The arity includes any row evidence.
        if self.concurrent
            && let ExprKind::Global(def) = func.kind
            && args.len() < (self.arity_of)(def)
            && let Some(value) = self.literal_pap(callee, &vals)
        {
            return value;
        }
        let cached = self.invariant_callback.filter(|(local, arity, _)| {
            *arity == vals.len() && matches!(func.kind, ExprKind::Local(value) if value == *local)
        });
        let boxed = if let Some((_, _, code)) = cached {
            self.apply_cached_callback(callee, &vals, code)
        } else {
            self.apply_n(callee, &vals)
        };
        match result_ty {
            Ty::Con(Con::Float) => self.owning_unbox(boxed),
            Ty::Con(Con::Int) => self.as_raw_int(boxed),
            _ => boxed,
        }
    }

    /// Applies an evaluated callee to boxed arguments. Scheduled unary calls
    /// pass their operand directly; the closure still sees uniform slots.
    fn apply_n(&mut self, callee: Value, vals: &[Value]) -> Value {
        if self.concurrent
            && let [argument] = vals
        {
            let f = self.runtime("fai_apply_one", 2, true);
            let call = self.builder.ins().call(f, &[callee, *argument]);
            return self.builder.inst_results(call)[0];
        }
        let args_ptr = self.spill(vals);
        let argc = self.builder.ins().iconst(types::I64, vals.len() as i64);
        let f = self.runtime("fai_apply_n", 3, true);
        if self.concurrent {
            let call = self.builder.ins().call(f, &[callee, argc, args_ptr]);
            return self.builder.inst_results(call)[0];
        }
        // Noncapturing functions and lambdas use immortal closure cells. For an
        // exact application their uniform entry can be called directly without
        // runtime dispatch or a closure drop. Keep every other shape on apply_n.
        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.append_block_param(done, types::I64);
        self.branch_to_immortal_entry(callee, argc, fast, slow);
        self.builder.switch_to_block(fast);
        self.builder.seal_block(fast);
        let code = self.builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            callee,
            rt::CLOSURE_CODE_OFFSET as i32,
        );
        let env = self.builder.ins().iadd_imm(callee, rt::CLOSURE_ENV_OFFSET as i64);
        let signature = code_signature(self.module);
        let signature = self.builder.import_signature(signature);
        let call = self.builder.ins().call_indirect(signature, code, &[env, args_ptr]);
        let value = self.builder.inst_results(call)[0];
        self.builder.ins().jump(done, &[value.into()]);
        self.builder.switch_to_block(slow);
        self.builder.seal_block(slow);
        let call = self.builder.ins().call(f, &[callee, argc, args_ptr]);
        let value = self.builder.inst_results(call)[0];
        self.builder.ins().jump(done, &[value.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        self.builder.block_params(done)[0]
    }

    /// Returns an immortal closure's exact uniform entry, null for the runtime
    /// path, or the reserved value 1 for canonical two-argument Int subtraction.
    fn callback_entry(&mut self, callee: Value, arity: usize) -> Value {
        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.append_block_param(done, types::I64);
        let argc = self.builder.ins().iconst(types::I64, arity as i64);
        self.branch_to_immortal_entry(callee, argc, fast, slow);
        self.builder.switch_to_block(fast);
        self.builder.seal_block(fast);
        let code = self.builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            callee,
            rt::CLOSURE_CODE_OFFSET as i32,
        );
        let code = if arity == 2 {
            let canonical = self.runtime_data_addr("FAI_INT_SUB_CLOSURE");
            let matches = self.builder.ins().icmp(IntCC::Equal, callee, canonical);
            let intrinsic = self.builder.ins().iconst(types::I64, CALLBACK_INT_SUB);
            self.builder.ins().select(matches, intrinsic, code)
        } else {
            code
        };
        self.builder.ins().jump(done, &[code.into()]);
        self.builder.switch_to_block(slow);
        self.builder.seal_block(slow);
        let null = self.builder.ins().iconst(types::I64, 0);
        self.builder.ins().jump(done, &[null.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        self.builder.block_params(done)[0]
    }

    fn branch_to_immortal_entry(&mut self, callee: Value, argc: Value, fast: Block, slow: Block) {
        let inspect = self.builder.create_block();
        let classify = self.builder.create_block();
        let arity_check = self.builder.create_block();
        let immediate = self.builder.ins().band_imm(callee, 1);
        self.builder.ins().brif(immediate, slow, &[], inspect, &[]);
        self.builder.switch_to_block(inspect);
        self.builder.seal_block(inspect);
        // An invariant callback may be a shared closure. Its header can change
        // concurrently even though its identity is fixed for the entire loop.
        let rc = if self.concurrent {
            self.builder.ins().atomic_load(types::I64, MemFlags::trusted(), callee)
        } else {
            self.builder.ins().load(types::I64, MemFlags::trusted(), callee, rt::RC_OFFSET as i32)
        };
        let compact = self.builder.ins().icmp_imm(IntCC::SignedLessThan, rc, 0);
        self.builder.ins().brif(compact, slow, &[], classify, &[]);
        self.builder.switch_to_block(classify);
        self.builder.seal_block(classify);
        let state = self.builder.ins().band_imm(rc, rt::RC_STATE_MASK as i64);
        let immortal = self.builder.ins().icmp_imm(
            IntCC::UnsignedGreaterThanOrEqual,
            state,
            rt::IMMORTAL_RC as i64,
        );
        let shared = self.builder.ins().band_imm(state, rt::MT_FLAG as i64);
        let local = self.builder.ins().icmp_imm(IntCC::Equal, shared, 0);
        let permanent = self.builder.ins().band(immortal, local);
        let descriptor = self.builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            callee,
            rt::DESC_OFFSET as i32,
        );
        let kind = self.builder.ins().load(types::I64, MemFlags::trusted(), descriptor, 0);
        let closure = self.builder.ins().icmp_imm(IntCC::Equal, kind, rt::KIND_CLOSURE as i64);
        let eligible = self.builder.ins().band(permanent, closure);
        self.builder.ins().brif(eligible, arity_check, &[], slow, &[]);
        self.builder.switch_to_block(arity_check);
        self.builder.seal_block(arity_check);
        let actual = self.builder.ins().load(
            types::I64,
            MemFlags::trusted(),
            callee,
            rt::CLOSURE_ARITY_OFFSET as i32,
        );
        let exact = self.builder.ins().icmp(IntCC::Equal, actual, argc);
        self.builder.ins().brif(exact, fast, &[], slow, &[]);
    }

    fn apply_cached_callback(&mut self, callee: Value, values: &[Value], code: Value) -> Value {
        let fast = self.builder.create_block();
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.append_block_param(done, types::I64);
        let direct =
            self.builder.ins().icmp_imm(IntCC::UnsignedGreaterThan, code, CALLBACK_INT_SUB);
        self.builder.ins().brif(direct, fast, &[], slow, &[]);
        self.builder.switch_to_block(fast);
        self.builder.seal_block(fast);
        let args = self.spill(values);
        let env = self.builder.ins().iadd_imm(callee, rt::CLOSURE_ENV_OFFSET as i64);
        let signature = code_signature(self.module);
        let signature = self.builder.import_signature(signature);
        let call = self.builder.ins().call_indirect(signature, code, &[env, args]);
        let value = self.builder.inst_results(call)[0];
        self.builder.ins().jump(done, &[value.into()]);
        self.builder.switch_to_block(slow);
        self.builder.seal_block(slow);
        if let [a, b] = values {
            let primitive = self.builder.create_block();
            let runtime = self.builder.create_block();
            self.builder.ins().brif(code, primitive, &[], runtime, &[]);
            self.builder.switch_to_block(primitive);
            self.builder.seal_block(primitive);
            let value = self.inline_arith_values(Prim::IntSub, *a, *b, FitsOp::Sub);
            self.builder.ins().jump(done, &[value.into()]);
            self.builder.switch_to_block(runtime);
            self.builder.seal_block(runtime);
        }
        let args = self.spill(values);
        let count = self.builder.ins().iconst(types::I64, values.len() as i64);
        let apply = self.runtime("fai_apply_n", 3, true);
        let call = self.builder.ins().call(apply, &[callee, count, args]);
        let value = self.builder.inst_results(call)[0];
        self.builder.ins().jump(done, &[value.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        self.builder.block_params(done)[0]
    }

    /// A bare consuming comparison of a call result is its last use in the RC
    /// tree. Keep the predicate, rather than materializing a comparator Int.
    fn fold_callback_comparison<'b>(
        &mut self,
        result: LocalId,
        value: &CExpr,
        body: &'b CExpr,
    ) -> Option<&'b CExpr> {
        let (callback, arity, code) = self.invariant_callback?;
        if arity != 2 {
            return None;
        }
        let ExprKind::Let { local, value: comparison, body: next } = &body.kind else {
            return None;
        };
        let ExprKind::Prim { op: Prim::IntLe, args: comparison_args } = &comparison.kind else {
            return None;
        };
        if !matches!(comparison_args.as_slice(), [CExpr { kind: ExprKind::Local(left), .. }, CExpr { kind: ExprKind::Lit(Lit::Int(0)), .. }] if *left == result)
        {
            return None;
        }
        let mut call = value;
        while let ExprKind::Dup { body, .. } = &call.kind {
            call = body;
        }
        let ExprKind::App { func, args, reuse, .. } = &call.kind else { return None };
        if args.len() != 2
            || !reuse.is_empty()
            || !matches!(func.kind, ExprKind::Local(id) if id == callback)
        {
            return None;
        }
        let [CExpr { kind: ExprKind::Local(left), .. }, CExpr { kind: ExprKind::Local(right), .. }] =
            args.as_slice()
        else {
            return None;
        };
        if self.niche_local(*left).is_some() || self.niche_local(*right).is_some() {
            return None;
        }
        let mut duplicates = Vec::new();
        let mut prefix = value;
        while let ExprKind::Dup { local, body } = &prefix.kind {
            if *local != callback && local != left && local != right {
                return None;
            }
            duplicates.push(*local);
            prefix = body;
        }
        let callee = self.expr(func);
        let a = self.expr_boxed(&args[0]);
        let b = self.expr_boxed(&args[1]);
        let canonical = self.builder.ins().icmp_imm(IntCC::Equal, code, CALLBACK_INT_SUB);
        let specialized = self.builder.create_block();
        let ordinary = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.append_block_param(done, types::I8);
        self.builder.ins().brif(canonical, specialized, &[], ordinary, &[]);
        self.builder.switch_to_block(specialized);
        self.builder.seal_block(specialized);
        let tag = self.builder.ins().band(a, b);
        let immediate = self.builder.ins().band_imm(tag, 1);
        let small = self.builder.create_block();
        let wide = self.builder.create_block();
        self.builder.ins().brif(immediate, small, &[], wide, &[]);
        self.builder.switch_to_block(small);
        self.builder.seal_block(small);
        // The difference of two signed 63-bit payloads fits signed 64 bits.
        let predicate = self.builder.ins().icmp(IntCC::SignedLessThanOrEqual, a, b);
        self.builder.ins().jump(done, &[predicate.into()]);
        self.builder.switch_to_block(wide);
        self.builder.seal_block(wide);
        for local in &duplicates {
            if *local != callback {
                self.dup_local(*local);
            }
        }
        let raw_a = self.as_raw_int(a);
        let raw_b = self.as_raw_int(b);
        let difference = self.builder.ins().isub(raw_a, raw_b);
        let predicate = self.builder.ins().icmp_imm(IntCC::SignedLessThanOrEqual, difference, 0);
        self.builder.ins().jump(done, &[predicate.into()]);
        self.builder.switch_to_block(ordinary);
        self.builder.seal_block(ordinary);
        for local in duplicates {
            self.dup_local(local);
        }
        let spill = self.spill(&[a, b]);
        let direct = self.builder.create_block();
        let runtime = self.builder.create_block();
        let returned = self.builder.create_block();
        self.builder.append_block_param(returned, types::I64);
        self.builder.ins().brif(code, direct, &[], runtime, &[]);
        self.builder.switch_to_block(direct);
        self.builder.seal_block(direct);
        let env = self.builder.ins().iadd_imm(callee, rt::CLOSURE_ENV_OFFSET as i64);
        let signature = code_signature(self.module);
        let signature = self.builder.import_signature(signature);
        let call = self.builder.ins().call_indirect(signature, code, &[env, spill]);
        let boxed = self.builder.inst_results(call)[0];
        self.builder.ins().jump(returned, &[boxed.into()]);
        self.builder.switch_to_block(runtime);
        self.builder.seal_block(runtime);
        let count = self.builder.ins().iconst(types::I64, 2);
        let apply = self.runtime("fai_apply_n", 3, true);
        let call = self.builder.ins().call(apply, &[callee, count, spill]);
        let boxed = self.builder.inst_results(call)[0];
        self.builder.ins().jump(returned, &[boxed.into()]);
        self.builder.switch_to_block(returned);
        self.builder.seal_block(returned);
        let boxed = self.builder.block_params(returned)[0];
        let raw = self.as_raw_int(boxed);
        let predicate = self.builder.ins().icmp_imm(IntCC::SignedLessThanOrEqual, raw, 0);
        self.builder.ins().jump(done, &[predicate.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        let predicate = self.builder.block_params(done)[0];
        let result = self.tag_bool(predicate);
        self.define_var(*local, result);
        Some(next)
    }

    /// Direct-calls the lifted function a closure local is bound to: its environment
    /// is the closure cell's env region (borrowed during the call), its arguments are
    /// boxed into the uniform slot array, and the closure is dropped afterward — the
    /// same machine call `fai_apply_n` makes for a saturated closure, minus the
    /// dispatch (descriptor/arity checks and the indirect code pointer). The closure
    /// may be static, stack, or heap: the env pointer and the final drop are uniform
    /// across all three.
    fn direct_closure_call(
        &mut self,
        f: LocalId,
        fnid: FnId,
        args: &[CExpr],
        result_ty: &Ty,
    ) -> Value {
        let closure = self.use_var(f);
        let vals: Vec<Value> = args.iter().map(|a| self.expr_boxed(a)).collect();
        let args_ptr = self.spill(&vals);
        let env = self.builder.ins().iadd_imm(closure, rt::CLOSURE_ENV_OFFSET as i64);
        let code_id = self.fn_ids[fnid.index()];
        let fref = self.module.declare_func_in_func(code_id, self.builder.func);
        let call = self.builder.ins().call(fref, &[env, args_ptr]);
        let boxed = self.builder.inst_results(call)[0];
        // Consume the closure exactly as `fai_apply_n` does — after the call, the
        // environment having been borrowed during it.
        self.call_drop(closure);
        match result_ty {
            Ty::Con(Con::Float) => self.owning_unbox(boxed),
            Ty::Con(Con::Int) => self.as_raw_int(boxed),
            _ => boxed,
        }
    }

    /// Marshals `args` per `def`'s [`FnAbi`] (a scalar-float register argument
    /// in an `f64` register, a monomorphic-int argument as a raw untagged `i64`,
    /// every other as the boxed/immediate word, behind the leading null environment)
    /// and direct-calls it, yielding the raw result (an `f64` register for a scalar
    /// float, a raw `i64` recorded raw for a monomorphic int, else the uniform word).
    /// Uniform entries receive one spilled argument array, with scalar Float
    /// arguments/results carried as raw bits.
    fn direct_call_value(&mut self, def: DefId, args: &[CExpr]) -> Value {
        let abi = (self.signature_of)(def);
        let borrowed = (self.borrows_of)(def);
        let null_env = self.builder.ins().iconst(types::I64, 0);
        let mut call_args = Vec::with_capacity(args.len() + 1);
        call_args.push(null_env);
        // Boxes freshly created from an unboxed scalar for a **borrowed** uniform
        // parameter are caller-owned temporaries the callee inspects but does not
        // drop, so the caller releases them after the call. A spread parameter
        // contributes its N `f64` components (see [`Self::marshal_args`]).
        let mut lent_boxes = Vec::new();
        self.marshal_args(&abi, &borrowed, args, &mut call_args, &mut lent_boxes);
        let result = if abi.register_abi {
            self.direct_call(def, args.len(), &abi, &call_args)
        } else {
            // Evidence-fused row-polymorphic self-calls and nullary initializers
            // use the uniform entry. The slot pointer is null for no arguments.
            // Scalar Floats use raw bits on this ABI; generic slots stay boxed.
            let slots: Vec<_> = call_args[1..]
                .iter()
                .map(|&value| if self.is_f64(value) { self.f64_to_i64(value) } else { value })
                .collect();
            let args_ptr = self.spill(&slots);
            let value = self.direct_call(def, args.len(), &abi, &[null_env, args_ptr]);
            if abi.float_return() { self.i64_to_f64(value) } else { value }
        };
        for b in lent_boxes {
            self.call_drop(b);
        }
        // A register int result arrives untagged; record it raw so callers treat it
        // so (its `I64` type cannot convey this).
        if abi.int_return() {
            self.mark_raw(result);
        }
        // A niche result arrives as the wrapper-free encoding; record it so callers
        // convert it to standard only where it crosses a uniform slot.
        if let Some(k) = abi.niche_return() {
            self.mark_niche(result, k);
        }
        result
    }

    /// A saturated direct call to top-level `def`. The raw result
    /// ([`Self::direct_call_value`]) is coerced to `result_ty`'s representation (the
    /// invariant: `f64` iff a scalar `Float`, a raw `i64` iff a monomorphic `Int`),
    /// unboxing a generic callee's boxed `Float`/`Int`.
    fn direct_application(&mut self, def: DefId, args: &[CExpr], result_ty: &Ty) -> Value {
        let result = self.direct_call_value(def, args);
        self.as_repr_of(result, result_ty)
    }

    /// An over-application of top-level `def` (`args.len() > arity`): direct-call the
    /// saturated prefix, then apply the surplus arguments to its (function) result
    /// through `apply_n`. The prefix's residual return is a function — never a scalar
    /// `Float` — so its result is the uniform boxed word fed straight to `apply_n`.
    fn over_application(
        &mut self,
        def: DefId,
        arity: usize,
        args: &[CExpr],
        result_ty: &Ty,
    ) -> Value {
        let (prefix, overflow) = args.split_at(arity);
        let f_result = self.direct_call_value(def, prefix);
        let callee = self.ensure_boxed(f_result);
        let vals: Vec<Value> = overflow.iter().map(|a| self.expr_boxed(a)).collect();
        let boxed = self.apply_n(callee, &vals);
        match result_ty {
            Ty::Con(Con::Float) => self.owning_unbox(boxed),
            Ty::Con(Con::Int) => self.as_raw_int(boxed),
            _ => boxed,
        }
    }

    /// Coerces `v` to the representation of `ty` (the invariant: `f64` iff a scalar
    /// `Float`, a raw untagged `i64` iff a monomorphic `Int`, else the uniform
    /// boxed/tagged word), unboxing/untagging or boxing/tagging as needed.
    fn as_repr_of(&mut self, v: Value, ty: &Ty) -> Value {
        match ty {
            Ty::Con(Con::Float) => {
                if self.is_f64(v) {
                    v
                } else {
                    self.owning_unbox(v)
                }
            }
            Ty::Con(Con::Int) => self.as_raw_int(v),
            // A niche value (e.g. a niche-returning direct call's result) stays
            // niche; it is converted to standard only at a uniform-slot boundary.
            _ if self.niche_of(v).is_some() => v,
            _ => self.ensure_boxed(v),
        }
    }

    /// Calls a definition's code symbol with already-marshalled `call_args`:
    /// environment plus registers, or environment plus a uniform slot array.
    /// `arity`/`abi` build the matching [`entry_signature`].
    fn direct_call(&mut self, def: DefId, arity: usize, abi: &FnAbi, call_args: &[Value]) -> Value {
        self.unique_float_cells.clear();
        let name = code_symbol(self.namer, def);
        let sig = entry_signature(self.module, arity, abi);
        let id = self.module.declare_function(&name, Linkage::Import, &sig).expect("declare code");
        let fref = self.module.declare_func_in_func(id, self.builder.func);
        let call = self.builder.ins().call(fref, call_args);
        self.builder.inst_results(call)[0]
    }

    /// A saturated direct call forwarding reuse tokens to the callee's token-taking
    /// `{base}__reuse` entry: the leading null environment, then one register per
    /// token slot (a forwarded token value, or the null token `0` for a padded
    /// slot), then the value arguments in registers per the callee's ABI. The
    /// result is coerced to `result_ty`'s representation, as for a plain direct
    /// call.
    fn direct_reuse_application(
        &mut self,
        def: DefId,
        args: &[CExpr],
        reuse: &[Option<LocalId>],
        result_ty: &Ty,
    ) -> Value {
        let abi = (self.signature_of)(def);
        let borrowed = (self.borrows_of)(def);
        let null_env = self.builder.ins().iconst(types::I64, 0);
        let mut call_args = Vec::with_capacity(1 + reuse.len() + args.len());
        call_args.push(null_env);
        // One leading register per reuse-token slot: the forwarded token value, or
        // the null token for a padded slot (the runtime treats it as "allocate
        // fresh"). Tokens are raw `i64` words, never reference-counted.
        for slot in reuse {
            let v = match slot {
                Some(t) => self.use_var(*t),
                // The null reuse token (`0`): the runtime allocates fresh for it.
                None => self.builder.ins().iconst(types::I64, 0),
            };
            call_args.push(v);
        }
        // The value arguments follow, marshalled exactly as a plain direct call.
        let mut lent_boxes = Vec::new();
        self.marshal_args(&abi, &borrowed, args, &mut call_args, &mut lent_boxes);
        let name = reuse_symbol(self.namer, def);
        let sig = reuse_entry_signature(self.module, reuse.len(), args.len(), &abi);
        let id = self
            .module
            .declare_function(&name, Linkage::Import, &sig)
            .expect("declare reuse entry");
        let fref = self.module.declare_func_in_func(id, self.builder.func);
        let call = self.builder.ins().call(fref, &call_args);
        let result = self.builder.inst_results(call)[0];
        for b in lent_boxes {
            self.call_drop(b);
        }
        if abi.int_return() {
            self.mark_raw(result);
        }
        if let Some(niche) = abi.niche_return() {
            self.mark_niche(result, niche);
        }
        self.as_repr_of(result, result_ty)
    }

    // -----------------------------------------------------------------------
    // Spread (fixed-shape float aggregate) calling convention.
    // -----------------------------------------------------------------------

    /// Translates the body of a spread-result function, returning its N typed
    /// components multi-value at every tail. A tail `if` returns from each branch
    /// directly (no merge); binders are emitted with their continuation recursed.
    fn spread_return_body(&mut self, e: &CExpr, reprs: &[Repr]) {
        if let Some(body) = self.ownership_prefix(e) {
            self.spread_return_body(body, reprs);
            return;
        }
        match &e.kind {
            ExprKind::Spread { components } => {
                // A field forwarded from a tagged payload can still have a
                // uniform marker type. The destination ABI determines whether
                // to consume its box and return a raw scalar.
                debug_assert_eq!(components.len(), reprs.len());
                let vals: Vec<Value> = components
                    .iter()
                    .zip(reprs)
                    .map(|(component, repr)| match repr {
                        Repr::ScalarFloat => self.expr_f64(component),
                        Repr::ScalarInt => {
                            let value = self.expr(component);
                            self.as_raw_int(value)
                        }
                        Repr::Uniform => self.expr_boxed(component),
                        _ => unreachable!("invalid spread result component"),
                    })
                    .collect();
                self.builder.ins().return_(&vals);
            }
            ExprKind::If { cond, then, els } => {
                let then_b = self.builder.create_block();
                let else_b = self.builder.create_block();
                self.boolean_branch(cond, then_b, else_b);
                let saved_bounds = self.bounds.clone();
                let saved_tags = self.known_tags.clone();
                self.builder.switch_to_block(then_b);
                self.builder.seal_block(then_b);
                self.bounds.refine(cond, true);
                self.refine_tag(cond, true);
                self.spread_return_body(then, reprs);
                self.builder.switch_to_block(else_b);
                self.builder.seal_block(else_b);
                self.bounds = saved_bounds;
                self.known_tags = saved_tags.clone();
                self.bounds.refine(cond, false);
                self.refine_tag(cond, false);
                self.spread_return_body(els, reprs);
                self.known_tags = saved_tags;
            }
            ExprKind::Let { local, value, body } => {
                if let Some(next) = self.fold_callback_comparison(*local, value, body) {
                    self.spread_return_body(next, reprs);
                    return;
                }
                if self.forward_boolean(*local, value, body) {
                    self.spread_return_body(body, reprs);
                    return;
                }
                self.bind_let(*local, value);
                self.spread_return_body(body, reprs);
            }
            ExprKind::LetMany { locals, value, body } => {
                if self.spread_self_tail(locals, value, body, reprs.len()) {
                    return;
                }
                self.bind_letmany(locals, value);
                self.spread_return_body(body, reprs);
            }
            ExprKind::Reset { value, token, body } => {
                let tok = self.reset_data(value);
                self.define_var(*token, tok);
                self.spread_return_body(body, reprs);
            }
            ExprKind::FreeReuse { token, body } => {
                let tok = self.use_var(*token);
                let f = self.runtime("fai_free_reuse", 1, false);
                self.builder.ins().call(f, &[tok]);
                self.spread_return_body(body, reprs);
            }
            ExprKind::Dup { local, body } => {
                self.dup_local(*local);
                self.spread_return_body(body, reprs);
            }
            ExprKind::Drop { local, body } => {
                self.drop_local(*local);
                self.spread_return_body(body, reprs);
            }
            // A boxed FFA value as the tail (defensive: SROA usually emits a
            // `Spread`): explode it into its scalar components and return them.
            _ => {
                let base = self.expr(e);
                let vals: Vec<_> = reprs
                    .iter()
                    .enumerate()
                    .map(|(index, repr)| {
                        if matches!(repr, Repr::ScalarFloat) {
                            self.float_field_value(base, FieldIndex::Const(index as u32))
                        } else {
                            let address =
                                self.field_slot_addr(base, FieldIndex::Const(index as u32));
                            let value = self.builder.ins().load(
                                types::I64,
                                MemFlags::trusted(),
                                address,
                                0,
                            );
                            if matches!(repr, Repr::ScalarInt) {
                                self.borrow_unbox_int_to_raw(value)
                            } else {
                                self.dup_value(value, &Ty::Error);
                                value
                            }
                        }
                    })
                    .collect();
                self.call_drop(base);
                self.builder.ins().return_(&vals);
            }
        }
    }

    /// An immediately returned self-call can carry its components in loop locals.
    /// Marshal first so borrowed scalar temporaries retain the ordinary call path.
    fn spread_self_tail(
        &mut self,
        locals: &[LocalId],
        call: &CExpr,
        body: &CExpr,
        n: usize,
    ) -> bool {
        let Some(header) = self.spread_loop else { return false };
        let ExprKind::Spread { components } = &body.kind else { return false };
        if locals.len() != n || components.len() != n || !components.iter().zip(locals).all(|(component, local)| matches!(component.kind, ExprKind::Local(value) if value == *local)) {
            return false;
        }
        let ExprKind::App { func, args, reuse, .. } = &call.kind else { return false };
        if !matches!(func.kind, ExprKind::Global(def) if def == self.lowered.def)
            || args.len() != self.lowered.entry().params.len()
            || !reuse.is_empty()
        {
            return false;
        }
        let abi = (self.signature_of)(self.lowered.def);
        let borrowed = (self.borrows_of)(self.lowered.def);
        let null = self.builder.ins().iconst(types::I64, 0);
        let mut values = vec![null];
        let mut lent = Vec::new();
        self.marshal_args(&abi, &borrowed, args, &mut values, &mut lent);
        // Escape analysis excludes frame-local closures and partials from
        // self-call arguments. A stack temporary used elsewhere in this
        // function cannot keep this particular call from looping. Borrowed
        // conversions created here still require a release after the call.
        if !lent.is_empty() {
            let result = self.direct_call_n(self.lowered.def, args.len(), &abi, &values, n);
            for value in lent {
                self.call_drop(value);
            }
            self.builder.ins().return_(&result);
            return true;
        }
        let params = self.lowered.entry().params.clone();
        let spread = self.lowered.entry_spread_params.clone();
        let mut values = values.into_iter().skip(1);
        for (position, param) in params.into_iter().enumerate() {
            if let Some(Some(components)) = spread.get(position) {
                for &component in components {
                    self.define_var(component, values.next().expect("spread argument"));
                }
            } else {
                self.define_var(param, values.next().expect("scalar argument"));
            }
        }
        debug_assert!(values.next().is_none());
        self.builder.ins().jump(header, &[]);
        true
    }

    /// Evaluates `e` to an `f64` (a component value is a scalar float; a boxed
    /// `Float` is unboxed, consuming it).
    fn expr_f64(&mut self, e: &CExpr) -> Value {
        let v = self.expr(e);
        if self.is_f64(v) { v } else { self.owning_unbox(v) }
    }

    fn expr_component(&mut self, e: &CExpr) -> Value {
        if e.ty == Ty::Con(Con::Float) {
            return self.expr_f64(e);
        }
        let value = self.expr(e);
        if e.ty == Ty::int() { self.as_raw_int(value) } else { self.ensure_boxed(value) }
    }

    /// Reads the N scalar-`f64` fields of a boxed FFA cell `base` (borrowing — the
    /// caller releases `base`).
    fn explode_boxed(&mut self, base: Value, n: usize) -> Vec<Value> {
        (0..n).map(|i| self.float_field_value(base, FieldIndex::Const(i as u32))).collect()
    }

    /// Evaluates a local multi-value expression without constructing a data cell.
    /// Each branch transfers the same component representations and ownership.
    fn local_components(&mut self, e: &CExpr, component_tys: &[Ty]) -> Vec<Value> {
        if let Some(body) = self.ownership_prefix(e) {
            return self.local_components(body, component_tys);
        }
        match &e.kind {
            ExprKind::Spread { components } => {
                components.iter().map(|component| self.expr_component(component)).collect()
            }
            ExprKind::If { cond, then, els } => {
                let left = self.builder.create_block();
                let right = self.builder.create_block();
                let merge = self.builder.create_block();
                for ty in component_tys {
                    let machine_ty =
                        if *ty == Ty::Con(Con::Float) { types::F64 } else { types::I64 };
                    self.builder.append_block_param(merge, machine_ty);
                }
                self.boolean_branch(cond, left, right);
                let saved_bounds = self.bounds.clone();
                let saved_tags = self.known_tags.clone();
                self.builder.switch_to_block(left);
                self.builder.seal_block(left);
                self.bounds.refine(cond, true);
                self.refine_tag(cond, true);
                let values = self.local_components(then, component_tys);
                let values: Vec<_> = values.into_iter().map(Into::into).collect();
                self.builder.ins().jump(merge, &values);
                self.builder.switch_to_block(right);
                self.builder.seal_block(right);
                self.bounds = saved_bounds.clone();
                self.known_tags = saved_tags.clone();
                self.bounds.refine(cond, false);
                self.refine_tag(cond, false);
                let values = self.local_components(els, component_tys);
                let values: Vec<_> = values.into_iter().map(Into::into).collect();
                self.builder.ins().jump(merge, &values);
                self.builder.switch_to_block(merge);
                self.builder.seal_block(merge);
                self.bounds = saved_bounds;
                self.known_tags = saved_tags;
                let values = self.builder.block_params(merge).to_vec();
                for (&value, ty) in values.iter().zip(component_tys) {
                    if *ty == Ty::int() {
                        self.mark_raw(value);
                    }
                }
                values
            }
            ExprKind::Let { local, value, body } => {
                self.bind_let(*local, value);
                self.local_components(body, component_tys)
            }
            ExprKind::LetMany { locals, value, body } => {
                self.bind_letmany(locals, value);
                self.local_components(body, component_tys)
            }
            ExprKind::Dup { local, body } => {
                self.dup_local(*local);
                self.local_components(body, component_tys)
            }
            ExprKind::Drop { local, body } => {
                self.drop_local(*local);
                self.local_components(body, component_tys)
            }
            ExprKind::Reset { value, token, body } => {
                let value = self.reset_data(value);
                self.define_var(*token, value);
                self.local_components(body, component_tys)
            }
            ExprKind::FreeReuse { token, body } => {
                let value = self.use_var(*token);
                let free = self.runtime("fai_free_reuse", 1, false);
                self.builder.ins().call(free, &[value]);
                self.local_components(body, component_tys)
            }
            ExprKind::Error => {
                let _ = self.expr(e);
                component_tys
                    .iter()
                    .map(|ty| {
                        if *ty == Ty::Con(Con::Float) {
                            self.builder.ins().f64const(Ieee64::with_bits(0))
                        } else if *ty == Ty::int() {
                            let value = self.builder.ins().iconst(types::I64, 0);
                            self.mark_raw(value)
                        } else {
                            self.builder.ins().iconst(types::I64, rt::FAI_UNIT)
                        }
                    })
                    .collect()
            }
            _ => unreachable!("local multi-value expression has a non-component tail"),
        }
    }

    /// Binds a `LetMany` to a spread call or a local branch-selected component group.
    fn bind_letmany(&mut self, locals: &[LocalId], value: &CExpr) {
        let results = if matches!(value.kind, ExprKind::App { .. } | ExprKind::Prim { .. }) {
            self.spread_call(value)
        } else {
            self.local_components(value, &component_types(value, locals.len()))
        };
        debug_assert_eq!(results.len(), locals.len());
        for (&l, v) in locals.iter().zip(results) {
            self.define_var(l, v);
        }
        if let ExprKind::App { func, args, .. } = &value.kind
            && let ExprKind::Global(def) = func.kind
        {
            self.bounds.transfer_many(locals, &(self.result_facts_of)(def), args);
        }
    }

    /// Direct-calls a saturated spread-returning callee, yielding its N typed
    /// result components.
    fn spread_call(&mut self, call: &CExpr) -> Vec<Value> {
        if let ExprKind::Prim { op, args } = &call.kind {
            return self.native_result_call(*op, args);
        }
        let ExprKind::App { func, args, .. } = &call.kind else {
            unreachable!("spread_call on a non-App")
        };
        let ExprKind::Global(def) = func.kind else {
            unreachable!("spread_call on an indirect call")
        };
        self.spread_call_parts(def, args)
    }

    /// The native ABI uses an explicit payload pointer so it is independent of
    /// platform aggregate-return conventions. The call always initializes the
    /// slot and transfers its one owned payload to the component local.
    fn native_result_call(&mut self, op: Prim, args: &[CExpr]) -> Vec<Value> {
        let borrowed = args.first().is_some_and(|arg| op.borrows_operand(&arg.ty));
        let symbol = op.native_result_symbol(borrowed).expect("native Result ABI");
        let mut values: Vec<_> = args.iter().map(|arg| self.expr_boxed(arg)).collect();
        let slot = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            8,
            3,
        ));
        let ptr = self.ptr();
        let pointer = self.builder.ins().stack_addr(ptr, slot, 0);
        values.push(pointer);
        let function = self.runtime(symbol, values.len(), true);
        let call = self.builder.ins().call(function, &values);
        let tag = self.builder.inst_results(call)[0];
        self.mark_raw(tag);
        let payload = self.builder.ins().stack_load(types::I64, slot, 0);
        vec![tag, payload]
    }

    /// Marshals `args` and direct-calls spread-returning `def`, yielding its N `f64`
    /// result components.
    fn spread_call_parts(&mut self, def: DefId, args: &[CExpr]) -> Vec<Value> {
        let abi = (self.signature_of)(def);
        let borrowed = (self.borrows_of)(def);
        let null_env = self.builder.ins().iconst(types::I64, 0);
        let mut call_args = vec![null_env];
        let mut lent_boxes = Vec::new();
        self.marshal_args(&abi, &borrowed, args, &mut call_args, &mut lent_boxes);
        let n = abi.spread_return().map_or(1, <[_]>::len);
        let results = self.direct_call_n(def, args.len(), &abi, &call_args, n);
        for b in lent_boxes {
            self.call_drop(b);
        }
        results
    }

    /// Reassembles typed spread components into a correctly tagged data cell,
    /// used where a spread call's result crosses a
    /// uniform boundary reached without a tracked local.
    fn box_components(&mut self, comps: &[Value]) -> Value {
        let n = comps.len();
        let mut scalars = 0;
        let bits: Vec<Value> = comps
            .iter()
            .enumerate()
            .map(|(index, &component)| {
                if self.is_f64(component) {
                    scalars |= 1u64 << index;
                    self.float_field_bits(component)
                } else {
                    self.ensure_boxed(component)
                }
            })
            .collect();
        let ptr = self.spill(&bits);
        let tag_v = self.builder.ins().iconst(types::I64, 0);
        let n_v = self.builder.ins().iconst(types::I64, n as i64);
        let desc = self.data_descriptor(scalars);
        let f = self.runtime("fai_make_data_scalar", 4, true);
        let call = self.builder.ins().call(f, &[desc, tag_v, n_v, ptr]);
        let result = self.builder.inst_results(call)[0];
        self.record_data_layout(result, 0, n, scalars);
        result
    }

    /// Marshals `args` into `call_args` per the callee `abi`: a spread parameter
    /// contributes its N `f64` components, every other parameter one word (the same
    /// rule as [`Self::direct_call_value`], factored for the spread paths). Boxes
    /// created for a borrowed parameter are pushed to `lent_boxes` (released by the
    /// caller after the call).
    fn marshal_args(
        &mut self,
        abi: &FnAbi,
        borrowed: &[bool],
        args: &[CExpr],
        call_args: &mut Vec<Value>,
        lent_boxes: &mut Vec<Value>,
    ) {
        for (i, a) in args.iter().enumerate() {
            if let Some(reprs) = abi.spread_param(i) {
                for cv in self.spread_arg_values(a, reprs.len()) {
                    call_args.push(cv);
                }
            } else if abi.float_param(i) {
                let v = self.expr(a);
                call_args.push(if self.is_f64(v) { v } else { self.owning_unbox(v) });
            } else if abi.int_param(i) {
                let v = self.expr(a);
                let v = self.as_raw_int(v);
                call_args.push(v);
            } else if let Some(k) = abi.niche_param(i) {
                let v = self.expr(a);
                let v = self.ensure_niche(v, k);
                call_args.push(v);
            } else {
                let raw = self.expr(a);
                let is_borrowed = borrowed.get(i).copied().unwrap_or(false);
                let v = if let Some(k) = self.niche_of(raw) {
                    if is_borrowed {
                        let dup = self.call1("fai_dup", raw);
                        let std = self.niche_to_std(dup, k);
                        lent_boxes.push(std);
                        std
                    } else {
                        self.niche_to_std(raw, k)
                    }
                } else {
                    let boxed = self.ensure_boxed(raw);
                    if boxed != raw && is_borrowed {
                        lent_boxes.push(boxed);
                    }
                    boxed
                };
                call_args.push(v);
            }
        }
    }

    /// The N `f64` component values of a spread call argument: a `Spread` node's
    /// components evaluated, or (defensively) a boxed FFA value exploded.
    fn spread_arg_values(&mut self, a: &CExpr, n: usize) -> Vec<Value> {
        if let ExprKind::Spread { components } = &a.kind {
            components.iter().map(|c| self.expr_f64(c)).collect()
        } else {
            let base = self.expr(a);
            let vals = self.explode_boxed(base, n);
            self.call_drop(base);
            vals
        }
    }

    /// Direct-calls `def` returning its `n` `f64` result components (the multi-result
    /// register convention).
    fn direct_call_n(
        &mut self,
        def: DefId,
        arity: usize,
        abi: &FnAbi,
        call_args: &[Value],
        n: usize,
    ) -> Vec<Value> {
        self.unique_float_cells.clear();
        let name = code_symbol(self.namer, def);
        let sig = entry_signature(self.module, arity, abi);
        let id = self.module.declare_function(&name, Linkage::Import, &sig).expect("declare code");
        let fref = self.module.declare_func_in_func(id, self.builder.func);
        let call = self.builder.ins().call(fref, call_args);
        let mut values = self.builder.inst_results(call)[..n].to_vec();
        for (value, repr) in values.iter_mut().zip(abi.spread_return().into_iter().flatten()) {
            if matches!(repr, Repr::ScalarInt) {
                *value = self.mark_raw(*value);
            }
        }
        values
    }

    fn make_closure(&mut self, func: FnId, captures: &[LocalId], alloc: ClosureAlloc) -> Value {
        let function = &self.lowered.fns[func.index()];
        if captures.is_empty()
            && function.params.len() == 2
            && tagged_int_leaf(function)
            && let ExprKind::Prim { op: Prim::IntSub, args } = &function.body.kind
            && matches!(args[0].kind, ExprKind::Local(local) if local == function.params[0])
            && matches!(args[1].kind, ExprKind::Local(local) if local == function.params[1])
        {
            return self.runtime_data_addr("FAI_INT_SUB_CLOSURE");
        }
        match alloc {
            ClosureAlloc::Static => self.static_closure(func),
            ClosureAlloc::Stack => self.stack_closure(func, captures),
            ClosureAlloc::Heap => self.heap_closure(func, captures),
        }
    }

    /// A non-capturing lambda has no per-activation environment, so it shares one
    /// immortal static closure (declared/defined by `build_def`) rather than
    /// allocating a cell at every evaluation — exactly like a top-level function
    /// referenced as a value. The immortal reference count makes the shared cell's
    /// `dup`/`drop` balance harmlessly (it is never freed).
    fn static_closure(&mut self, func: FnId) -> Value {
        let data = self.lambda_closures[func.index()].expect("non-capturing lambda static closure");
        self.immortal_address(data)
    }

    /// A capturing lambda that provably does not escape its creating activation:
    /// the closure cell lives in this stack frame instead of the heap. It is laid
    /// out exactly like a heap closure (so `apply_n`, `dup`, and the env scan are
    /// unchanged) but tagged with the stack descriptor, so when its reference count
    /// reaches zero the runtime releases its captures yet does *not* free the cell
    /// (the frame reclaims the slot on return). Escape analysis guarantees no
    /// reference outlives the frame, so the stack pointer never dangles.
    fn stack_closure(&mut self, func: FnId, captures: &[LocalId]) -> Value {
        let arity = self.lowered.fns[func.index()].params.len() as i64;
        let n = captures.len();
        let size = rt::CLOSURE_ENV_OFFSET + n * 8;
        let ptr = self.ptr();

        let slot = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            u32::try_from(size).expect("closure cell size"),
            3, // 8-byte alignment: a closure value is a tagged pointer (low bits clear).
        ));
        let addr = self.builder.ins().stack_addr(ptr, slot, 0);

        // Header: rc = 1, descriptor = &FAI_STACK_CLOSURE_DESC, size.
        let one = self.builder.ins().iconst(types::I64, 1);
        self.store_field(addr, rt::RC_OFFSET, one);
        let desc = self.runtime_data_addr("FAI_STACK_CLOSURE_DESC");
        self.store_field(addr, rt::DESC_OFFSET, desc);
        let size_v = self.builder.ins().iconst(types::I64, size as i64);
        self.store_field(addr, rt::SIZE_OFFSET, size_v);

        // Code pointer, arity, env count.
        let code_id = self.fn_ids[func.index()];
        let fref = self.module.declare_func_in_func(code_id, self.builder.func);
        let code_ptr = self.builder.ins().func_addr(ptr, fref);
        self.store_field(addr, rt::CLOSURE_CODE_OFFSET, code_ptr);
        let arity_v = self.builder.ins().iconst(types::I64, arity);
        self.store_field(addr, rt::CLOSURE_ARITY_OFFSET, arity_v);
        let count_v = self.builder.ins().iconst(types::I64, n as i64);
        self.store_field(addr, rt::CLOSURE_ENV_COUNT_OFFSET, count_v);

        // Captured environment slots. The reference-count pass has already
        // duplicated each capture where it is still live afterward (`MakeClosure`
        // consumes its captures). Slots are uniform `i64`, so a captured float is
        // boxed in.
        for (i, &c) in captures.iter().enumerate() {
            let v = self.use_var(c);
            let boxed = self.ensure_boxed(v);
            self.store_field(addr, rt::CLOSURE_ENV_OFFSET + i * 8, boxed);
        }
        addr
    }

    /// A capturing lambda that may escape: a heap-allocated, reference-counted cell
    /// built by the runtime.
    fn heap_closure(&mut self, func: FnId, captures: &[LocalId]) -> Value {
        let arity = self.lowered.fns[func.index()].params.len() as i64;
        let code_id = self.fn_ids[func.index()];
        let ptr = self.ptr();
        let fref = self.module.declare_func_in_func(code_id, self.builder.func);
        let code_ptr = self.builder.ins().func_addr(ptr, fref);

        // Build the environment array. The reference-count pass has already
        // duplicated each captured value where it is still live afterward
        // (`MakeClosure` consumes its captures), so the values are stored
        // directly into the env.
        let mut env_vals = Vec::with_capacity(captures.len());
        for &c in captures {
            // Environment slots are uniform `i64`, so a captured float is boxed in.
            let v = self.use_var(c);
            env_vals.push(self.ensure_boxed(v));
        }
        let env_ptr = self.spill(&env_vals);

        let arity_v = self.builder.ins().iconst(types::I64, arity);
        let count_v = self.builder.ins().iconst(types::I64, captures.len() as i64);
        let f = self.runtime("fai_make_closure", 4, true);
        let call = self.builder.ins().call(f, &[code_ptr, arity_v, count_v, env_ptr]);
        self.builder.inst_results(call)[0]
    }

    /// Stores `value` at byte `offset` of the object at `addr` (a trusted,
    /// 8-aligned heap/stack cell write).
    fn store_field(&mut self, addr: Value, offset: usize, value: Value) {
        let off = i32::try_from(offset).expect("field offset");
        self.builder.ins().store(MemFlags::trusted(), value, addr, off);
    }

    /// The address of an imported runtime data symbol (e.g. a static descriptor).
    fn runtime_data_addr(&mut self, name: &str) -> Value {
        let ptr = self.ptr();
        let id =
            self.module.declare_data(name, Linkage::Import, false, false).expect("runtime data");
        let gv = self.module.declare_data_in_func(id, self.builder.func);
        self.builder.ins().symbol_value(ptr, gv)
    }

    /// Builds an under-applied call to a known function as a stack-allocated partial
    /// application — the [`stack_closure`](Self::stack_closure) analogue for a PAP.
    /// Escape analysis has proven the partial application does not outlive the frame,
    /// so its cell lives here (tagged `KIND_STACK_PAP`); the runtime applies it,
    /// `dup`s it, and scans its children exactly as for a heap PAP, but releases its
    /// children without freeing the cell when it dies. The target is the callee's
    /// immortal static closure, the stored arguments are owned (uniform `i64`).
    fn stack_pap(&mut self, def: DefId, args: &[CExpr]) -> Value {
        let n = args.len();
        let size = rt::PAP_ARGS_OFFSET + n * 8;
        let ptr = self.ptr();

        // Evaluate the boxed arguments before reserving the cell.
        let arg_vals: Vec<Value> = args.iter().map(|a| self.expr_boxed(a)).collect();

        let slot = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            u32::try_from(size).expect("pap cell size"),
            3, // 8-byte alignment: a function value is a tagged pointer.
        ));
        let addr = self.builder.ins().stack_addr(ptr, slot, 0);

        // Header: rc = 1, descriptor = &FAI_STACK_PAP_DESC, size.
        let one = self.builder.ins().iconst(types::I64, 1);
        self.store_field(addr, rt::RC_OFFSET, one);
        let desc = self.runtime_data_addr("FAI_STACK_PAP_DESC");
        self.store_field(addr, rt::DESC_OFFSET, desc);
        let size_v = self.builder.ins().iconst(types::I64, size as i64);
        self.store_field(addr, rt::SIZE_OFFSET, size_v);

        // Target function: the callee's immortal static closure (its value form).
        let name = closure_symbol(self.namer, def);
        let data_id = self
            .module
            .declare_data(&name, Linkage::Import, false, false)
            .expect("pap target closure");
        let gv = self.module.declare_data_in_func(data_id, self.builder.func);
        let func_val = self.builder.ins().symbol_value(ptr, gv);
        self.store_field(addr, rt::PAP_FUNC_OFFSET, func_val);
        let nargs_v = self.builder.ins().iconst(types::I64, n as i64);
        self.store_field(addr, rt::PAP_NARGS_OFFSET, nargs_v);
        for (i, &v) in arg_vals.iter().enumerate() {
            self.store_field(addr, rt::PAP_ARGS_OFFSET + i * 8, v);
        }
        addr
    }

    /// Spills values to a stack array and yields its address (for `apply_n` /
    /// `make_closure`). An empty array yields a null pointer (never read).
    fn spill(&mut self, vals: &[Value]) -> Value {
        if vals.is_empty() {
            return self.builder.ins().iconst(types::I64, 0);
        }
        let size = u32::try_from(vals.len() * 8).expect("array size");
        let slot = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            size,
            3,
        ));
        for (i, &v) in vals.iter().enumerate() {
            let offset = i32::try_from(i * 8).expect("slot offset");
            self.builder.ins().stack_store(v, slot, offset);
        }
        let ptr = self.ptr();
        self.builder.ins().stack_addr(ptr, slot, 0)
    }

    fn conditional(&mut self, cond: &CExpr, then: &CExpr, els: &CExpr) -> Value {
        // Merge known Boolean arms as predicates. Reapply the uniform tag once
        // afterward, retaining the predicate for any local Boolean consumers.
        let merge_bool = then.ty == Ty::bool() && els.ty == Ty::bool();
        let mut budget = 12;
        if crate::scalar_select::integer_arm(then, &|local| self.is_int_local(local), &mut budget)
            && crate::scalar_select::integer_arm(
                els,
                &|local| self.is_int_local(local),
                &mut budget,
            )
        {
            let cv = self.expr(cond);
            let is_true = self.truth_value(cv);
            let saved_bounds = self.bounds.clone();
            let saved_tags = self.known_tags.clone();
            let left = self.expr(then);
            let right = self.expr(els);
            self.bounds = saved_bounds;
            self.known_tags = saved_tags;
            debug_assert!(self.is_raw_int(left) && self.is_raw_int(right));
            let selected = self.builder.ins().select(is_true, left, right);
            return self.mark_raw(selected);
        }

        let then_b = self.builder.create_block();
        let else_b = self.builder.create_block();
        self.boolean_branch(cond, then_b, else_b);

        // The merge block's parameter type follows the branches' actual
        // representation (`f64` for an unboxed float, else the uniform word). This
        // is read from the then-branch value rather than the node's static type,
        // because desugared `match` arms are wrapped in `If` nodes typed `Error`.
        self.builder.switch_to_block(then_b);
        self.builder.seal_block(then_b);
        // Refine the fact graph along each branch with the dominating guard; restore
        // the pre-branch facts afterward (neither branch's added facts survive the
        // merge).
        let saved_bounds = self.bounds.clone();
        let saved_tags = self.known_tags.clone();
        self.bounds.refine(cond, true);
        self.refine_tag(cond, true);
        let tv = self.expr(then);
        let merge_b = self.builder.create_block();
        let merge_ty = self.builder.func.dfg.value_type(tv);
        let then_predicate = merge_bool
            .then(|| {
                let value = self.builder.func.dfg.resolve_aliases(tv);
                self.bool_predicates.get(&value).copied()
            })
            .flatten();
        // A bridge defers the representation choice until the other arm is
        // known, without converting a uniform result from an opaque call.
        let then_bridge = then_predicate.map(|_| self.builder.create_block());
        // The merge representation follows the then-branch value (a desugared
        // `match`'s `<error>` fall-through is always in the else position, so the
        // then value is reliable): `f64` for an unboxed float, a raw untagged word
        // for an unboxed int (recorded below), else the uniform word.
        let merge_raw = self.is_raw_int(tv);
        // The merge also follows the then-branch's niche representation; the else
        // branch is reconciled to it below (the two branches share a type, but not
        // necessarily a representation — one may be a niche value and the other a
        // standard one from a generic source).
        let merge_niche = self.niche_of(tv);
        if let Some(bridge) = then_bridge {
            self.builder.ins().jump(bridge, &[]);
        } else {
            self.builder.append_block_param(merge_b, merge_ty);
            self.builder.ins().jump(merge_b, &[tv.into()]);
        }

        self.builder.switch_to_block(else_b);
        self.builder.seal_block(else_b);
        self.bounds = saved_bounds.clone();
        self.known_tags = saved_tags.clone();
        self.bounds.refine(cond, false);
        self.refine_tag(cond, false);
        let ev = self.expr(els);
        let else_predicate = {
            let value = self.builder.func.dfg.resolve_aliases(ev);
            self.bool_predicates.get(&value).copied()
        };
        let predicates = then_predicate.zip(else_predicate);
        if then_bridge.is_some() {
            self.builder.append_block_param(
                merge_b,
                if predicates.is_some() { types::I8 } else { merge_ty },
            );
        }
        // Reconcile the else value to the merge's representation: to the then
        // branch's niche scheme (converting a standard value), or to standard if the
        // then branch is standard but the else is niche.
        let ev = match merge_niche {
            Some(k) => self.ensure_niche(ev, k),
            None if self.niche_of(ev).is_some() => self.ensure_boxed(ev),
            None => ev,
        };
        // Reconcile tagged versus raw integers too: equal Cranelift types do not
        // imply equal representations. The error fallthrough is never observed.
        let ev = if let Some((_, predicate)) = predicates {
            predicate
        } else {
            self.coerce_repr(ev, merge_ty, merge_raw)
        };
        self.builder.ins().jump(merge_b, &[ev.into()]);

        if let Some(bridge) = then_bridge {
            self.builder.switch_to_block(bridge);
            self.builder.seal_block(bridge);
            let value = predicates.map_or(tv, |(predicate, _)| predicate);
            self.builder.ins().jump(merge_b, &[value.into()]);
        }

        self.builder.switch_to_block(merge_b);
        self.builder.seal_block(merge_b);
        // Past the merge only the pre-branch facts hold.
        self.bounds = saved_bounds;
        self.known_tags = saved_tags;
        let result = self.builder.block_params(merge_b)[0];
        if predicates.is_some() {
            return self.tag_bool(result);
        }
        if merge_raw {
            self.mark_raw(result);
        }
        if let Some(k) = merge_niche {
            self.mark_niche(result, k);
        }
        result
    }

    /// Reconciles a value with a branch/loop merge representation. Integer tag
    /// conversions apply even when both machine types are `I64`; a bitcast
    /// between machine types is only needed for an unreachable error fallthrough.
    fn coerce_repr(&mut self, v: Value, ty: types::Type, raw_int: bool) -> Value {
        let vt = self.builder.func.dfg.value_type(v);
        if vt == ty {
            if raw_int {
                self.as_raw_int(v)
            } else if self.is_raw_int(v) {
                self.ensure_boxed(v)
            } else {
                v
            }
        } else if ty == types::F64 {
            self.i64_to_f64(v)
        } else {
            self.f64_to_i64(v)
        }
    }

    /// Code-generates a tail-call loop: a header block the loop-carried locals flow
    /// into (carried as cranelift variables, so the header is sealed only after its
    /// `Recur` back-edges are emitted), an exit block carrying the loop's result,
    /// and the body translated in tail position.
    ///
    /// The exit block's parameter type is fixed **lazily**, by the first tail value
    /// that jumps to it (see [`Self::jump_to_exit`]), rather than from the loop
    /// node's static type. A desugared `match` wraps its arms in `If` nodes typed
    /// `Error`, so the loop node's recorded type can be unreliable; reading the
    /// actual value's representation (as the `if`-merge does) keeps an unboxed
    /// `f64` loop result from being mistaken for a boxed word.
    fn join(&mut self, params: &[LocalId], body: &CExpr, result_ty: &Ty) -> Value {
        if !self.concurrent
            && !self.unique_string_versioned
            && let Some(plan) = crate::string_loop::plan(params, body, &self.var_tys)
        {
            self.unique_string_versioned = true;
            // Ordinary startup may begin with an empty, shared or sliced value.
            // Nonempty appends establish a unique buffer without retaining the
            // old owner, so re-enter this guard with the new loop state.
            let recheck = plan.recheck.then(|| self.builder.create_block());
            if let Some(guard) = recheck {
                self.builder.ins().jump(guard, &[]);
                self.builder.switch_to_block(guard);
            }
            let string = self.use_var(plan.root);
            let count = self.builder.ins().load(
                types::I64,
                MemFlags::trusted(),
                string,
                rt::RC_OFFSET as i32,
            );
            let descriptor = self.builder.ins().load(
                types::I64,
                MemFlags::trusted(),
                string,
                rt::DESC_OFFSET as i32,
            );
            let length = self.builder.ins().load(
                types::I64,
                MemFlags::trusted(),
                string,
                rt::STRING_LEN_OFFSET as i32,
            );
            let unique = self.builder.ins().icmp_imm(IntCC::Equal, count, 1);
            let inline = self.inline_string_descriptor(descriptor);
            let nonempty = self.builder.ins().icmp_imm(IntCC::NotEqual, length, 0);
            let eligible = self.builder.ins().band(unique, inline);
            let eligible = self.builder.ins().band(eligible, nonempty);
            let fast = self.builder.create_block();
            let ordinary = self.builder.create_block();
            let done = self.builder.create_block();
            self.builder.append_block_param(done, types::I64);
            self.builder.ins().brif(eligible, fast, &[], ordinary, &[]);
            let bounds = self.bounds.clone();
            let array_tags = self.array_float_tag.clone();
            self.builder.switch_to_block(fast);
            self.builder.seal_block(fast);
            self.unique_string_locals = plan.aliases;
            let result = self.join_plain(params, body, result_ty);
            self.builder.ins().jump(done, &[result.into()]);
            self.unique_string_locals.clear();
            self.bounds = bounds.clone();
            self.array_float_tag = array_tags.clone();
            self.builder.switch_to_block(ordinary);
            self.builder.seal_block(ordinary);
            let result = self.join_with_reentry(params, body, result_ty, recheck);
            self.builder.ins().jump(done, &[result.into()]);
            if let Some(guard) = recheck {
                self.builder.seal_block(guard);
            }
            self.builder.switch_to_block(done);
            self.builder.seal_block(done);
            self.bounds = bounds;
            self.array_float_tag = array_tags;
            self.unique_string_versioned = false;
            return self.builder.block_params(done)[0];
        }
        if !self.concurrent
            && !self.unique_array_versioned
            && let Some(plan) = crate::array_loop::plan(params, body, &self.var_tys)
        {
            self.unique_array_versioned = true;
            let array = self.use_var(plan.root);
            let count = self.builder.ins().load(
                types::I64,
                MemFlags::trusted(),
                array,
                rt::RC_OFFSET as i32,
            );
            let unique = self.builder.ins().icmp_imm(IntCC::Equal, count, 1);
            let fast = self.builder.create_block();
            let shared = self.builder.create_block();
            let done = self.builder.create_block();
            self.builder.append_block_param(done, types::I64);
            self.builder.ins().brif(unique, fast, &[], shared, &[]);
            let bounds = self.bounds.clone();
            let array_tags = self.array_float_tag.clone();
            self.builder.switch_to_block(fast);
            self.builder.seal_block(fast);
            self.unique_array_locals = plan.aliases;
            let value = self.join_plain(params, body, result_ty);
            self.builder.ins().jump(done, &[value.into()]);
            self.unique_array_locals.clear();
            self.bounds = bounds.clone();
            self.array_float_tag = array_tags.clone();
            self.builder.switch_to_block(shared);
            self.builder.seal_block(shared);
            let value = self.join_plain(params, body, result_ty);
            self.builder.ins().jump(done, &[value.into()]);
            self.builder.switch_to_block(done);
            self.builder.seal_block(done);
            self.bounds = bounds;
            self.array_float_tag = array_tags;
            self.unique_array_versioned = false;
            return self.builder.block_params(done)[0];
        }
        self.join_plain(params, body, result_ty)
    }

    fn join_plain(&mut self, params: &[LocalId], body: &CExpr, result_ty: &Ty) -> Value {
        self.join_with_reentry(params, body, result_ty, None)
    }

    /// A startup version may send its back-edges through an enclosing guard.
    /// Parameter rebinding is identical to an ordinary loop back-edge.
    fn join_with_reentry(
        &mut self,
        params: &[LocalId],
        body: &CExpr,
        _result_ty: &Ty,
        reentry: Option<Block>,
    ) -> Value {
        let saved_tags = std::mem::take(&mut self.known_tags);
        let mut layout_tags = FxHashMap::default();
        // Keep single-buffer scans' predicates local: extending their lifetime
        // can spill a hot scalar. Copy/merge loops amortize several layout reads.
        let generic_arrays =
            params.iter().filter(|p| self.var_ty(**p).is_some_and(is_generic_array)).count();
        if self.array_tag_cacheable && !self.concurrent && generic_arrays >= 2 {
            let stable = crate::array_layout::invariant(params, body);
            for &param in params {
                if stable.contains(&param) && self.var_ty(param).is_some_and(is_generic_array) {
                    let base = self.use_var(param);
                    let tag = self.array_float_tag_for(base);
                    layout_tags.insert(param, tag);
                }
            }
        }
        let mut affine = Vec::new();
        if !self.concurrent {
            for predicate in crate::affine_predicates::plan(params, body) {
                if ![
                    predicate.counter,
                    predicate.invariant,
                    predicate.operand,
                    predicate.difference,
                ]
                .iter()
                .all(|local| self.is_int_local(*local))
                {
                    continue;
                }
                let invariant = self.use_var(predicate.invariant);
                let counter = self.use_var(predicate.counter);
                let value = if predicate.sum {
                    self.builder.ins().iadd(invariant, counter)
                } else {
                    self.builder.ins().isub(invariant, counter)
                };
                let variable = self.builder.declare_var(types::I64);
                self.builder.def_var(variable, value);
                affine.push((predicate, variable));
            }
        }
        let header = self.builder.create_block();
        let exit = self.builder.create_block();

        // The loop-carried locals already hold their initial values (parameters
        // and, for a spine-building loop, the hole). Enter the header.
        self.builder.ins().jump(header, &[]);
        self.builder.switch_to_block(header);
        // The header stays unsealed: its `Recur` back-edge predecessors are still
        // to be emitted while translating the body.

        let fixed_point = (!self.concurrent && affine.is_empty())
            .then(|| crate::fixed_point::plan(params, body, &self.var_tys))
            .flatten()
            .filter(|plan| {
                self.is_int_local(params[plan.counter])
                    && match plan.bound {
                        crate::fixed_point::Bound::Parameter(index) => {
                            self.is_int_local(params[index])
                        }
                        crate::fixed_point::Bound::Literal(_) => true,
                    }
                    && plan.floats.iter().all(|i| self.is_f64_local(params[*i]))
            });
        let prev = self.loop_ctx.replace(LoopCtx {
            fixed_point,
            affine,
            header: reentry.unwrap_or(header),
            exit,
            params: params.to_vec(),
            exit_raw: false,
            exit_niche: None,
        });
        // Precompute each loop-carried generic array parameter's float self-tag here
        // at the header (which dominates the loop body), keyed by the header's
        // per-iteration block-parameter value, so the body's generic element
        // accesses reuse one descriptor load instead of one per element touch. Only
        // when the body re-tags no buffer (see [`Self::array_float_tag`]); the key is
        // this loop's value, so it neither conflicts with the entry cache nor leaks
        // to post-loop code (those use other values). A proven layout-preserving
        // back-edge reuses its entry predicate without retaining an array owner.
        if self.array_tag_cacheable {
            let carried: Vec<LocalId> = params
                .iter()
                .copied()
                .filter(|p| self.var_ty(*p).is_some_and(is_generic_array))
                .collect();
            for p in carried {
                let base = self.use_var(p);
                let tag = layout_tags.get(&p).copied().unwrap_or_else(|| self.array_is_float(base));
                self.array_float_tag.insert(base, tag);
            }
        }
        // The loop body is analyzed from the entry facts (the inductively-valid loop
        // invariant): the loop-carried parameters are the function's parameters, and
        // the fold proved the entry facts hold at every back-edge.
        self.bounds = self.entry_bounds.clone();
        self.expr_tail(body);
        // Capture the loop result's representation (set by the tail values) before
        // restoring the enclosing loop context.
        let exit_raw = self.loop_ctx.as_ref().is_some_and(|c| c.exit_raw);
        let exit_niche = self.loop_ctx.as_ref().and_then(|c| c.exit_niche);
        self.loop_ctx = prev;

        self.builder.seal_block(header);
        // Every reachable loop exits through at least one tail value, which has
        // appended the exit parameter. A loop with no exit (only back-edges) is
        // unreachable past the header; give its exit a uniform parameter so the
        // result read stays well-formed.
        if self.builder.func.dfg.block_params(exit).is_empty() {
            self.builder.append_block_param(exit, types::I64);
        }
        self.builder.switch_to_block(exit);
        self.builder.seal_block(exit);
        let result = self.builder.block_params(exit)[0];
        if exit_raw {
            self.mark_raw(result);
        }
        if let Some(k) = exit_niche {
            self.mark_niche(result, k);
        }
        self.known_tags = saved_tags;
        result
    }

    /// Jumps to the enclosing loop's exit with `v`. The first such jump fixes the
    /// exit parameter's type to `v`'s actual representation (`f64` for an unboxed
    /// float, else the uniform word); later jumps coerce to it. This makes the
    /// loop result's representation follow the tail values rather than a static
    /// type a desugared `match` may have recorded as `Error`.
    fn jump_to_exit(&mut self, v: Value) {
        let exit = self.loop_ctx.as_ref().expect("exit inside a loop").exit;
        let v = if self.builder.func.dfg.block_params(exit).is_empty() {
            let ty = self.builder.func.dfg.value_type(v);
            self.builder.append_block_param(exit, ty);
            // Fix the loop result's representation from this first tail value (a raw
            // untagged int and a niche `Option` are both `I64`, indistinguishable
            // from a tagged word by type).
            let raw = self.is_raw_int(v);
            let niche = self.niche_of(v);
            if let Some(ctx) = self.loop_ctx.as_mut() {
                ctx.exit_raw = raw;
                ctx.exit_niche = niche;
            }
            v
        } else {
            // Reconcile this tail value to the loop result's representation (fixed by
            // the first tail value), then to the exit block parameter's type.
            let exit_niche = self.loop_ctx.as_ref().and_then(|c| c.exit_niche);
            let v = match exit_niche {
                Some(k) => self.ensure_niche(v, k),
                None if self.niche_of(v).is_some() => self.ensure_boxed(v),
                None => v,
            };
            let exit_ty = self.builder.func.dfg.block_params(exit)[0];
            let exit_ty = self.builder.func.dfg.value_type(exit_ty);
            let exit_raw = self.loop_ctx.as_ref().is_some_and(|c| c.exit_raw);
            self.coerce_repr(v, exit_ty, exit_raw)
        };
        self.builder.ins().jump(exit, &[v.into()]);
    }

    /// Links a freshly built cell into the spine through the hole: store the cell
    /// where the destination points, then advance the destination to the cell's
    /// recursive `field` (its next hole). Returns the new destination.
    fn hole_fill(&mut self, hole: LocalId, cell: &CExpr, field: u32) -> Value {
        let cellv = self.expr(cell);
        let dst = self.use_var(hole);
        self.builder.ins().store(MemFlags::trusted(), cellv, dst, 0);
        // A boxed value is its own pointer (low bit clear), so the field address is
        // a constant offset from the cell.
        self.field_slot_addr(cellv, FieldIndex::Const(field))
    }

    /// Versions one bounded owned-map continuation after a single unique/all-Float
    /// header test. The generic branch keeps boxed/shared interoperability; the
    /// common branch reads and resets raw slots without repeated metadata tests.
    fn version_float_map(&mut self, local: LocalId, value: &CExpr, body: &CExpr) -> bool {
        if self.float_layout_versioned
            || self.concurrent
            || !matches!(value.kind, ExprKind::Prim { op: Prim::ArrayTake, .. })
            || fai_core::helper_inline::node_count(body) > 256
        {
            return false;
        }
        let Some(fields) = fai_core::ir::ffa_arity(&value.ty) else { return false };
        self.float_layout_versioned = true;
        let result = self.expr(value);
        self.define_var(local, result);
        self.bce_transfer(local, value);
        let cell = self.use_var(local);
        if self.data_layouts.contains_key(&cell) {
            self.expr_tail(body);
            return true;
        }
        let expected = (1u64 << fields) - 1;
        let header = self.builder.ins().atomic_load(types::I64, MemFlags::trusted(), cell);
        let expected_header =
            rt::compact_data_metadata(0, fields, expected).expect("bounded Float aggregate") | 1;
        let raw = self.builder.ins().icmp_imm(IntCC::Equal, header, expected_header as i64);
        let fast = self.builder.create_block();
        let generic = self.builder.create_block();
        let saved_bounds = self.bounds.clone();
        let saved_layouts = self.data_layouts.clone();
        let saved_unique = self.unique_float_cells.clone();
        self.builder.ins().brif(raw, fast, &[], generic, &[]);
        self.builder.switch_to_block(fast);
        self.builder.seal_block(fast);
        self.data_layouts.insert(cell, expected);
        self.unique_float_cells.insert(cell);
        self.expr_tail(body);
        self.builder.switch_to_block(generic);
        self.builder.seal_block(generic);
        self.bounds = saved_bounds;
        self.data_layouts = saved_layouts.clone();
        self.unique_float_cells = saved_unique.clone();
        self.expr_tail(body);
        self.data_layouts = saved_layouts;
        self.unique_float_cells = saved_unique;
        true
    }

    /// Translates an expression in tail position within a `Join` body: `Recur`
    /// jumps to the loop header, `HoleClose` and plain base values jump to the loop
    /// exit with the loop's result, control flow recurses in tail position, and
    /// binders are emitted with their continuation recursed.
    fn expr_tail(&mut self, e: &CExpr) {
        if let Some(body) = self.ownership_prefix(e) {
            self.expr_tail(body);
            return;
        }
        match &e.kind {
            ExprKind::If { cond, then, els } => {
                if self.select_recur(cond, then, els) {
                    return;
                }
                let then_b = self.builder.create_block();
                let else_b = self.builder.create_block();
                self.boolean_branch(cond, then_b, else_b);
                let saved_bounds = self.bounds.clone();
                let saved_tags = self.known_tags.clone();
                self.builder.switch_to_block(then_b);
                self.builder.seal_block(then_b);
                self.bounds.refine(cond, true);
                self.refine_tag(cond, true);
                self.expr_tail(then);
                self.builder.switch_to_block(else_b);
                self.builder.seal_block(else_b);
                self.bounds = saved_bounds;
                self.known_tags = saved_tags.clone();
                self.bounds.refine(cond, false);
                self.refine_tag(cond, false);
                self.expr_tail(els);
                self.known_tags = saved_tags;
            }
            ExprKind::Let { local, value, body } => {
                if let Some(next) = self.fold_callback_comparison(*local, value, body) {
                    self.expr_tail(next);
                    return;
                }
                if self.version_float_map(*local, value, body) {
                    return;
                }
                if self.forward_boolean(*local, value, body) {
                    self.expr_tail(body);
                    return;
                }
                self.bind_let(*local, value);
                self.expr_tail(body);
            }
            ExprKind::LetMany { locals, value, body } => {
                self.bind_letmany(locals, value);
                self.expr_tail(body);
            }
            ExprKind::Reset { value, token, body } => {
                let tok = self.reset_data(value);
                self.define_var(*token, tok);
                self.expr_tail(body);
            }
            ExprKind::FreeReuse { token, body } => {
                let tok = self.use_var(*token);
                let f = self.runtime("fai_free_reuse", 1, false);
                self.builder.ins().call(f, &[tok]);
                self.expr_tail(body);
            }
            ExprKind::Dup { local, body } => {
                self.dup_local(*local);
                self.expr_tail(body);
            }
            ExprKind::Drop { local, body } => {
                // The continuation is terminal, so the drop is emitted before it.
                // Reference counting placed the drop after the local's last use, so
                // neither the back-edge arguments nor the exit value read it.
                self.drop_local(*local);
                self.expr_tail(body);
            }
            ExprKind::Recur { args } => self.recur(args),
            ExprKind::HoleClose { hole, base } => {
                let basev = self.expr(base);
                let dst = self.use_var(*hole);
                self.builder.ins().store(MemFlags::trusted(), basev, dst, 0);
                let slot = self.result_slot.expect("a spine-building loop has a result slot");
                let result = self.builder.ins().load(types::I64, MemFlags::trusted(), slot, 0);
                self.jump_to_exit(result);
            }
            // Any other tail expression is the loop's value (a plain tail-call
            // loop's base case): evaluate it and exit. `jump_to_exit` fixes the
            // exit representation from this value and coerces a later `<error>`.
            _ => {
                let v = self.expr(e);
                self.jump_to_exit(v);
            }
        }
    }

    /// A `Recur` back-edge: evaluate the new loop-carried values (which may read the
    /// current ones), then reassign every loop local and jump to the header.
    fn recur(&mut self, args: &[CExpr]) {
        let vals: Vec<Value> = args.iter().map(|a| self.expr(a)).collect();
        self.recur_values(vals);
    }

    /// Chooses bounded, total integer next-state values without branching. Any
    /// non-scalar owner must be the same already-evaluated local in both arms.
    fn select_recur(&mut self, condition: &CExpr, then: &CExpr, els: &CExpr) -> bool {
        let Some(context) = &self.loop_ctx else { return false };
        if context.params.len() > 8 {
            return false;
        }
        let mut budget = 32;
        let raw = |local| self.is_int_local(local);
        let Some(left) = crate::scalar_select::loop_arm(then, &raw, &mut budget) else {
            return false;
        };
        let Some(right) = crate::scalar_select::loop_arm(els, &raw, &mut budget) else {
            return false;
        };
        if left.args.len() != context.params.len() || right.args.len() != context.params.len() {
            return false;
        }
        if left
            .bindings
            .iter()
            .chain(&right.bindings)
            .any(|(local, _)| context.params.contains(local))
            || left
                .bindings
                .iter()
                .any(|(local, _)| right.bindings.iter().any(|(other, _)| local == other))
        {
            return false;
        }
        for ((a, b), param) in left.args.iter().zip(right.args).zip(&context.params) {
            if a == b && matches!(a.kind, ExprKind::Local(_)) {
                continue;
            }
            if !raw(*param)
                || !crate::scalar_select::integer_arm(a, &raw, &mut budget)
                || !crate::scalar_select::integer_arm(b, &raw, &mut budget)
            {
                return false;
            }
        }
        let value = self.expr(condition);
        let condition = self.truth_value(value);
        let saved_bounds = self.bounds.clone();
        for arm in [&left, &right] {
            self.bounds = saved_bounds.clone();
            for &(local, value) in &arm.bindings {
                let result = self.expr(value);
                self.define_var(local, result);
                self.bce_transfer(local, value);
            }
        }
        self.bounds = saved_bounds;
        let values = left
            .args
            .iter()
            .zip(right.args)
            .map(|(a, b)| {
                let left = self.expr(a);
                if a == b {
                    return left;
                }
                let right = self.expr(b);
                debug_assert!(self.is_raw_int(left) && self.is_raw_int(right));
                let selected = self.builder.ins().select(condition, left, right);
                self.mark_raw(selected)
            })
            .collect();
        self.recur_values(values);
        true
    }

    /// Rebinds a fully evaluated next state, including auxiliary loop evidence.
    fn recur_values(&mut self, mut vals: Vec<Value>) {
        let (header, params, fixed) = {
            let ctx = self.loop_ctx.as_ref().expect("recur inside a loop");
            (ctx.header, ctx.params.clone(), ctx.fixed_point.clone())
        };
        if let Some(fixed) = fixed {
            let mut stable = self.builder.ins().iconst(types::I8, 1);
            for position in fixed.floats {
                let old = self.use_var(params[position]);
                let old_bits = self.f64_to_i64(old);
                let new_bits = self.f64_to_i64(vals[position]);
                let same = self.builder.ins().icmp(IntCC::Equal, old_bits, new_bits);
                stable = self.builder.ins().band(stable, same);
            }
            let bound = match fixed.bound {
                crate::fixed_point::Bound::Parameter(index) => self.use_var(params[index]),
                crate::fixed_point::Bound::Literal(value) => {
                    self.builder.ins().iconst(types::I64, value)
                }
            };
            let next = self.builder.ins().select(stable, bound, vals[fixed.counter]);
            vals[fixed.counter] = self.mark_raw(next);
        }
        for (param, val) in params.iter().zip(vals) {
            self.define_var(*param, val);
        }
        let affine = self.loop_ctx.as_ref().expect("recur inside a loop").affine.clone();
        for (predicate, variable) in affine {
            let current = self.builder.use_var(variable);
            let step = if predicate.sum { predicate.step } else { predicate.step.wrapping_neg() };
            let next = self.builder.ins().iadd_imm(current, step);
            self.builder.def_var(variable, next);
        }
        self.builder.ins().jump(header, &[]);
    }
}

/// Whether `n` fits the 63-bit immediate range.
fn fits_immediate(n: i64) -> bool {
    ((n << 1) >> 1) == n
}

/// Whether values of `ty` are always immediates (so dup/drop are no-ops). `Int`
/// is excluded because it boxes on overflow; only `Bool`, `Unit`, and `Char` are
/// unconditionally immediate.
fn is_immediate_ty(ty: &Ty) -> bool {
    matches!(ty, Ty::Unit | Ty::Con(Con::Bool) | Ty::Con(Con::Char))
}

/// Types needing an immortality guard before a serial inline decrement.
/// Scheduled code can additionally emit static data and boxed Int constants:
/// its runtime calls always handle immortal counts, even without a caller guard.
/// Niche payloads are handled separately by the caller.
fn may_be_immortal(ty: &Ty) -> bool {
    matches!(
        ty,
        Ty::Con(Con::String | Con::Bytes)
            | Ty::Arrow(..)
            | Ty::Var(_)
            | Ty::Error
            | Ty::EffectArg(_)
    )
}

/// Lists have one nonnullary shape: two uniform cons fields, even for Floats.
fn is_list_ty(ty: &Ty) -> bool {
    match ty {
        Ty::Con(Con::List) => true,
        Ty::App(head, _) => is_list_ty(head),
        _ => false,
    }
}

/// Whether values of `ty` are *always* boxed heap objects (never an immediate),
/// so an inlined dup/drop can safely skip the immediate tag-check. `String` and
/// `Float` are unconditionally heap-allocated; a tuple always has its elements; a
/// non-empty record (closed or open) always has at least one field; interface
/// dictionaries and closures are always boxed. Deliberately excludes `Int` (a
/// small value is an immediate), discriminated unions and `List` (a nullary
/// constructor is an immediate), the empty record, and type variables / unknowns.
fn is_always_boxed_ty(ty: &Ty) -> bool {
    // An `Array` (applied as `App(Con::Array, elem)`) is always a heap object —
    // even an empty one — so it never needs the maybe-immediate tag check.
    fn array_head(ty: &Ty) -> bool {
        match ty {
            Ty::Con(Con::Array) => true,
            Ty::App(h, _) => array_head(h),
            _ => false,
        }
    }
    match ty {
        Ty::Con(Con::String | Con::Bytes | Con::Float)
        | Ty::Tuple(_)
        | Ty::Interface(_)
        | Ty::Arrow(..) => true,
        Ty::Record(row) => !row.fields.is_empty(),
        _ => array_head(ty),
    }
}

/// Whether a value of `ty` *may* be an immediate at runtime even though the type
/// is not statically a known immediate or scalar: a **type variable** (the
/// instantiation is unknown, and is very often `Int`/`Char`/a nullary tag), or a
/// discriminated union / `List` / empty record (whose nullary constructors are
/// immediates). For these, structural `=`/`compare` is lowered with an inline
/// immediate fast path that guards the out-of-line structural fallback, so the
/// common immediate case (e.g. `Int` keys in a generic `Dict`, or sorting an
/// `Int` list) is an inline word compare rather than a runtime call.
///
/// Excludes the statically immediate types (handled bare), the scalar `Int`/
/// `Float` (handled by their own branches), every [`is_always_boxed_ty`] type
/// (always boxed, so the guard would always miss — keep the direct structural
/// call), and `Ty::Error` (an erased mutual-recursion combined function or an
/// ill-typed program — keep the conservative call).
fn is_maybe_immediate_ty(ty: &Ty) -> bool {
    !is_immediate_ty(ty)
        && !is_always_boxed_ty(ty)
        && !matches!(ty, Ty::Con(Con::Int) | Ty::Con(Con::Float) | Ty::Error)
}

/// The most fields a fixed-shape aggregate may have for its `=`/`compare` to be
/// inlined field-wise; a wider cell keeps the out-of-line structural call (the
/// runtime loop handles any width in fixed code). Every field emits inline
/// comparison code, so this bounds generated-code growth.
const AGG_FIELD_CAP: usize = 8;

/// How a fixed-shape aggregate field is compared inline (see
/// [`inline_aggregate_fields`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AggField {
    /// A statically-immediate field (`Bool`/`Char`/`Unit`): the slot word is a
    /// tagged immediate, so `=` is a bare word compare and `compare` untags and
    /// compares the payloads.
    Immediate,
    /// An `Int` field: the slot word is a tagged immediate or a boxed (overflowed)
    /// `Int`, so comparison takes the immediate guard with the borrowed structural
    /// fallback (the scalar-`Int` path, on the borrowed field word).
    Int,
    /// Any other provably uniform field (`String`, `List`, or a nested
    /// aggregate): a boxed-or-immediate value word compared through the
    /// borrowing structural runtime call, which dispatches on the field's own
    /// descriptor.
    Boxed,
}

/// Classifies a fixed-shape aggregate operand for inline field-wise comparison,
/// returning each field's [`AggField`] in heap-layout order (tuples positional,
/// records sorted by label), or `None` when the shape is not inline-eligible: a
/// non-aggregate, an open or empty record, a width over `cap`, a field whose type
/// may be a **direct `Float` field** after instantiation or opacity erasure. A Float
/// field is stored as raw `f64` bits, which can be neither read soundly by static
/// type (a generically-built cell stores the field boxed) nor passed to the
/// structural runtime (which expects a value word, not raw bits) — so a shape with
/// a direct `Float` field keeps the descriptor-driven runtime call. A *nested*
/// aggregate or a `Float` reached through a boxed field is a pointer slot, so it
/// stays eligible and is compared as [`AggField::Boxed`].
fn inline_aggregate_fields(ty: &Ty, cap: usize) -> Option<Vec<AggField>> {
    let field_tys: Vec<&Ty> = match ty {
        Ty::Tuple(elems) => elems.iter().collect(),
        Ty::Record(row) if row.tail == RowEnd::Closed && !row.fields.is_empty() => {
            row.fields.iter().map(|(_, t)| t).collect()
        }
        _ => return None,
    };
    if field_tys.is_empty() || field_tys.len() > cap {
        return None;
    }
    let mut fields = Vec::with_capacity(field_tys.len());
    for t in field_tys {
        let kind = match t {
            // A raw-bits scalar `Float` or an erased field is not inline-eligible.
            _ if may_use_scalar_slot(t) => return None,
            _ if is_immediate_ty(t) => AggField::Immediate,
            Ty::Con(Con::Int) => AggField::Int,
            _ => AggField::Boxed,
        };
        fields.push(kind);
    }
    Some(fields)
}

/// Whether `ty` is a boxed *leaf* — a heap object with no reference-counted
/// children — so a dead one is freed directly, with no child release. The boxed
/// `Int` and `Float` kinds are leaves. `String` is **not**: a `String` value may be
/// a borrowing slice whose one child is the base it views, so a dead string is
/// released through the child-scanning runtime drop (which is a direct free for the
/// inline representation and releases the base for a slice).
/// A known array of immediate elements or raw Floats likewise has no child owners.
fn is_leaf_boxed_ty(ty: &Ty) -> bool {
    matches!(ty, Ty::Con(Con::Int | Con::Float)) || fai_core::ir::reference_free_array(ty)
}

/// Whether `ty` is a data type that may also be an immediate — a discriminated
/// union or `List`, whose nullary constructors (`None`, `[]`, …) are immediates —
/// so an inlined drop must tag-check before touching the cell.
fn is_data_maybe_immediate(ty: &Ty) -> bool {
    fn head(ty: &Ty) -> bool {
        match ty {
            Ty::Adt(_) | Ty::Con(Con::List) => true,
            Ty::App(h, _) => head(h),
            _ => false,
        }
    }
    head(ty)
}

/// Component types survive split calls, including their uniform owned state.
fn component_types(value: &CExpr, count: usize) -> Vec<Ty> {
    fai_core::ir::aggregate_field_types(&value.ty)
        .filter(|types| types.len() == count)
        .unwrap_or_else(|| vec![Ty::Con(Con::Float); count])
}

/// Records local types for representation and reference-count specialization.
/// Unknown marker types retain their existing conservative handling.
pub(crate) fn collect_local_types(e: &CExpr, out: &mut FxHashMap<usize, Ty>) {
    let note = |out: &mut FxHashMap<usize, Ty>, local: LocalId, ty: &Ty| {
        if !matches!(ty, Ty::Error) {
            out.insert(local.index(), ty.clone());
        }
    };
    match &e.kind {
        ExprKind::Local(l) => note(out, *l, &e.ty),
        ExprKind::Lit(_) | ExprKind::Global(_) | ExprKind::MakeClosure { .. } | ExprKind::Error => {
        }
        ExprKind::Prim { args, .. }
        | ExprKind::Foreign { args, .. }
        | ExprKind::MakeData { args, .. } => {
            args.iter().for_each(|a| collect_local_types(a, out));
        }
        ExprKind::App { func, args, .. } => {
            collect_local_types(func, out);
            args.iter().for_each(|a| collect_local_types(a, out));
        }
        ExprKind::If { cond, then, els } => {
            collect_local_types(cond, out);
            collect_local_types(then, out);
            collect_local_types(els, out);
        }
        ExprKind::Let { local, value, body } => {
            note(out, *local, &value.ty);
            collect_local_types(value, out);
            collect_local_types(body, out);
        }
        // Split-result locals retain each component's own representation.
        ExprKind::Spread { components } => {
            components.iter().for_each(|a| collect_local_types(a, out));
        }
        ExprKind::LetMany { locals, value, body } => {
            for (l, ty) in locals.iter().zip(component_types(value, locals.len())) {
                note(out, *l, &ty);
            }
            collect_local_types(value, out);
            collect_local_types(body, out);
        }
        ExprKind::DataTag { base, .. } => collect_local_types(base, out),
        ExprKind::DataField { base, .. } => collect_local_types(base, out),
        ExprKind::Reset { value, body, .. } => {
            collect_local_types(value, out);
            collect_local_types(body, out);
        }
        ExprKind::FreeReuse { body, .. } => collect_local_types(body, out),
        ExprKind::Dup { body, .. } | ExprKind::Drop { body, .. } => collect_local_types(body, out),
        ExprKind::Join { body, .. } | ExprKind::HoleStart { body, .. } => {
            collect_local_types(body, out);
        }
        ExprKind::Recur { args } => args.iter().for_each(|a| collect_local_types(a, out)),
        ExprKind::HoleFill { cell, .. } => collect_local_types(cell, out),
        ExprKind::HoleClose { base, .. } => collect_local_types(base, out),
    }
}

/// Records, across the body, which locals are observed as a scalar `Float`
/// (`float_seen`) and which are observed as any other (or unknown) type
/// (`other_seen`), at the same points [`collect_local_types`] reads: every
/// `Local` use and each `let` binding. A local is an unboxed `f64` only when it is
/// in `float_seen` and not in `other_seen` (see [`Translator::collect_f64_locals`]).
fn collect_float_observations(
    e: &CExpr,
    float_seen: &mut FxHashSet<usize>,
    other_seen: &mut FxHashSet<usize>,
) {
    fn note(
        local: LocalId,
        ty: &Ty,
        float_seen: &mut FxHashSet<usize>,
        other: &mut FxHashSet<usize>,
    ) {
        if matches!(ty, Ty::Con(Con::Float)) {
            float_seen.insert(local.index());
        } else {
            other.insert(local.index());
        }
    }
    match &e.kind {
        ExprKind::Local(l) => note(*l, &e.ty, float_seen, other_seen),
        ExprKind::Lit(_) | ExprKind::Global(_) | ExprKind::MakeClosure { .. } | ExprKind::Error => {
        }
        ExprKind::Prim { args, .. }
        | ExprKind::Foreign { args, .. }
        | ExprKind::MakeData { args, .. } => {
            args.iter().for_each(|a| collect_float_observations(a, float_seen, other_seen));
        }
        ExprKind::App { func, args, .. } => {
            collect_float_observations(func, float_seen, other_seen);
            args.iter().for_each(|a| collect_float_observations(a, float_seen, other_seen));
        }
        ExprKind::If { cond, then, els } => {
            collect_float_observations(cond, float_seen, other_seen);
            collect_float_observations(then, float_seen, other_seen);
            collect_float_observations(els, float_seen, other_seen);
        }
        ExprKind::Let { local, value, body } => {
            note(*local, &value.ty, float_seen, other_seen);
            collect_float_observations(value, float_seen, other_seen);
            collect_float_observations(body, float_seen, other_seen);
        }
        // Record every split-result component even when it is otherwise unused.
        ExprKind::Spread { components } => {
            components.iter().for_each(|a| collect_float_observations(a, float_seen, other_seen));
        }
        ExprKind::LetMany { locals, value, body } => {
            for (l, ty) in locals.iter().zip(component_types(value, locals.len())) {
                note(*l, &ty, float_seen, other_seen);
            }
            collect_float_observations(value, float_seen, other_seen);
            collect_float_observations(body, float_seen, other_seen);
        }
        ExprKind::DataTag { base, .. } | ExprKind::DataField { base, .. } => {
            collect_float_observations(base, float_seen, other_seen);
        }
        ExprKind::Reset { value, body, .. } => {
            collect_float_observations(value, float_seen, other_seen);
            collect_float_observations(body, float_seen, other_seen);
        }
        ExprKind::FreeReuse { body, .. } => {
            collect_float_observations(body, float_seen, other_seen);
        }
        ExprKind::Dup { body, .. } | ExprKind::Drop { body, .. } => {
            collect_float_observations(body, float_seen, other_seen);
        }
        ExprKind::Join { body, .. } | ExprKind::HoleStart { body, .. } => {
            collect_float_observations(body, float_seen, other_seen);
        }
        ExprKind::Recur { args } => {
            args.iter().for_each(|a| collect_float_observations(a, float_seen, other_seen));
        }
        ExprKind::HoleFill { cell, .. } => {
            collect_float_observations(cell, float_seen, other_seen);
        }
        ExprKind::HoleClose { base, .. } => {
            collect_float_observations(base, float_seen, other_seen);
        }
    }
}

/// Records, across the body, which locals are observed as `Int` (`int_seen`) and
/// which as any other (or unknown) type (`other_seen`), at the same points
/// [`collect_local_types`] reads: every `Local` use and each `let` binding. A
/// local is an untagged raw `i64` only when it is in `int_seen` and not in
/// `other_seen` (see [`Translator::collect_int_locals`]). Offset-evidence locals
/// used only inside a `FieldIndex::Dyn` (never as a bare `Local` node) are not
/// observed here, so they are not classified raw — and entry evidence parameters
/// are forced out regardless during ABI reconciliation.
fn collect_int_observations(
    e: &CExpr,
    int_seen: &mut FxHashSet<usize>,
    other_seen: &mut FxHashSet<usize>,
) {
    fn note(
        local: LocalId,
        ty: &Ty,
        int_seen: &mut FxHashSet<usize>,
        other: &mut FxHashSet<usize>,
    ) {
        if matches!(ty, Ty::Con(Con::Int)) {
            int_seen.insert(local.index());
        } else {
            other.insert(local.index());
        }
    }
    match &e.kind {
        ExprKind::Local(l) => note(*l, &e.ty, int_seen, other_seen),
        ExprKind::Lit(_) | ExprKind::Global(_) | ExprKind::MakeClosure { .. } | ExprKind::Error => {
        }
        ExprKind::Prim { args, .. }
        | ExprKind::Foreign { args, .. }
        | ExprKind::MakeData { args, .. } => {
            args.iter().for_each(|a| collect_int_observations(a, int_seen, other_seen));
        }
        ExprKind::App { func, args, .. } => {
            collect_int_observations(func, int_seen, other_seen);
            args.iter().for_each(|a| collect_int_observations(a, int_seen, other_seen));
        }
        ExprKind::If { cond, then, els } => {
            collect_int_observations(cond, int_seen, other_seen);
            collect_int_observations(then, int_seen, other_seen);
            collect_int_observations(els, int_seen, other_seen);
        }
        ExprKind::Let { local, value, body } => {
            note(*local, &value.ty, int_seen, other_seen);
            if matches!(
                fai_core::bounds::peel_rc(value).kind,
                ExprKind::Prim { op: Prim::IntBox, .. }
            ) {
                other_seen.insert(local.index());
            }
            collect_int_observations(value, int_seen, other_seen);
            collect_int_observations(body, int_seen, other_seen);
        }
        // A split result may carry a raw Int alongside a uniform owned state.
        ExprKind::Spread { components } => {
            components.iter().for_each(|a| collect_int_observations(a, int_seen, other_seen));
        }
        ExprKind::LetMany { locals, value, body } => {
            for (local, ty) in locals.iter().zip(component_types(value, locals.len())) {
                note(*local, &ty, int_seen, other_seen);
            }
            collect_int_observations(value, int_seen, other_seen);
            collect_int_observations(body, int_seen, other_seen);
        }
        ExprKind::DataTag { base, .. } | ExprKind::DataField { base, .. } => {
            collect_int_observations(base, int_seen, other_seen);
        }
        ExprKind::Reset { value, body, .. } => {
            collect_int_observations(value, int_seen, other_seen);
            collect_int_observations(body, int_seen, other_seen);
        }
        ExprKind::FreeReuse { body, .. } => {
            collect_int_observations(body, int_seen, other_seen);
        }
        ExprKind::Dup { body, .. } | ExprKind::Drop { body, .. } => {
            collect_int_observations(body, int_seen, other_seen);
        }
        ExprKind::Join { body, .. } | ExprKind::HoleStart { body, .. } => {
            collect_int_observations(body, int_seen, other_seen);
        }
        ExprKind::Recur { args } => {
            args.iter().for_each(|a| collect_int_observations(a, int_seen, other_seen));
        }
        ExprKind::HoleFill { cell, .. } => {
            collect_int_observations(cell, int_seen, other_seen);
        }
        ExprKind::HoleClose { base, .. } => {
            collect_int_observations(base, int_seen, other_seen);
        }
    }
}

/// The inlined dup strategy for a value of statically known type `ty`: a no-op
/// for an immediate, an unconditional increment for an always-boxed value, else a
/// tag-checked increment (the safe default for `Int`, data, and unknown types).
fn dup_class(ty: &Ty) -> DupPlan {
    // A monomorphic scalar `Float` local is an unboxed `f64`, which carries no
    // reference count. (A `Float` *field* inside a cell stays boxed and is handled
    // by the cell's drop, not here.)
    if is_immediate_ty(ty) || matches!(ty, Ty::Con(Con::Float)) {
        DupPlan::NoOp
    } else {
        DupPlan::Incr { tag_check: !is_always_boxed_ty(ty) }
    }
}

/// The inlined drop strategy for a value of statically known type `ty`. The
/// tag-check is elided only for types that are provably never an immediate
/// ([`is_always_boxed_ty`]); a fixed-shape cell unrolls its field releases, a
/// boxed leaf frees directly, other data releases its children via the runtime,
/// and an unrecognized type falls back to the runtime drop.
fn drop_class(ty: &Ty) -> DropPlan {
    // An unboxed scalar `Float` local carries no reference count (see `dup_class`).
    if is_immediate_ty(ty) || matches!(ty, Ty::Con(Con::Float)) {
        return DropPlan::NoOp;
    }
    if let Some(fields) = fixed_shape_drop(ty, MAX_INLINE_DROP_BOXED_FIELDS) {
        return DropPlan::Fixed(fields);
    }
    let always_boxed = is_always_boxed_ty(ty);
    if is_leaf_boxed_ty(ty) {
        return DropPlan::Leaf { tag_check: !always_boxed };
    }
    if always_boxed || is_data_maybe_immediate(ty) {
        return DropPlan::Data { tag_check: !always_boxed };
    }
    DropPlan::Runtime
}

/// The inlined drop strategy for a value in *uniform* (boxed/tagged) representation
/// — an element read from an array slot, where a `Float` is the boxed cell it is in
/// the slot rather than the unboxed scalar a `Float` *local* is. Identical to
/// [`drop_class`] except a `Float` is released as an always-boxed leaf, not skipped.
fn uniform_drop_class(ty: &Ty) -> DropPlan {
    if matches!(ty, Ty::Con(Con::Float)) {
        return DropPlan::Leaf { tag_check: false };
    }
    drop_class(ty)
}

/// The element type of an `Array` operand (`App(Con::Array, elem)`), or `None` when
/// the type is not a recognizable array — a bare `Ty::Error` operand or a non-array
/// type — so the caller keeps the out-of-line runtime call. An erased
/// `App(Con::Array, Error)` (the combined mutual-recursion function) still matches,
/// with `Error` as its element, handled by the uniform inline path.
fn array_elem(ty: &Ty) -> Option<&Ty> {
    match ty {
        Ty::App(head, elem) if matches!(head.as_ref(), Ty::Con(Con::Array)) => Some(elem),
        _ => None,
    }
}

/// Whether an array element type might be a raw-`f64` slot at runtime — a type
/// variable or an erased element (the combined mutual-recursion function), where
/// the static type cannot decide. A concrete element (`Int`, `Float`, a record,
/// `String`, …) is decided statically, so it never needs the runtime self-tag
/// check. Drives the generic get/set/push paths, which branch on the array's (or
/// pushed value's) descriptor at runtime.
fn elem_may_be_float(elem: &Ty) -> bool {
    matches!(elem, Ty::Var(_) | Ty::Error)
}

/// A nominal field can be an opaque scalar alias. Without construction evidence
/// its physical layout is read from the descriptor, just like a generic field.
fn field_may_be_float(ty: &Ty) -> bool {
    match ty {
        Ty::Var(_) | Ty::Error | Ty::Adt(_) => true,
        Ty::App(head, _) => field_may_be_float(head),
        _ => false,
    }
}

/// Whether `ty` is an `Array` whose element might be a raw-`f64` slot at runtime —
/// i.e. a generic-element array (`Array 'a`). Such an array's element access takes
/// the runtime self-tag path, so precomputing its self-tag once pays off.
fn is_generic_array(ty: &Ty) -> bool {
    array_elem(ty).is_some_and(elem_may_be_float)
}

/// Whether this (already lambda-lifted) function body contains an `Array`
/// construction (`ArrayWithCapacity`) or append (`ArrayPush`) primitive, so its
/// code generation inlines a pooled allocation and needs the thread's free-list
/// heads base fetched once at entry (see [`Translator::pool_heads_base`]). A
/// nested lambda's allocations live in its own lifted function, so they do not
/// match here.
fn body_uses_array_alloc(e: &CExpr) -> bool {
    match &e.kind {
        ExprKind::Prim { op, args, .. } => {
            // Reserved pushes cannot grow, but can still stamp a Float layout.
            // Keep descriptor-cache eligibility conservative for these builders.
            matches!(op, Prim::ArrayWithCapacity | Prim::ArrayPush | Prim::ArrayPushReserved)
                || args.iter().any(body_uses_array_alloc)
        }
        ExprKind::Lit(_)
        | ExprKind::Local(_)
        | ExprKind::Global(_)
        | ExprKind::MakeClosure { .. }
        | ExprKind::Error => false,
        ExprKind::Foreign { args, .. }
        | ExprKind::MakeData { args, .. }
        | ExprKind::Recur { args }
        | ExprKind::Spread { components: args } => args.iter().any(body_uses_array_alloc),
        ExprKind::App { func, args, .. } => {
            body_uses_array_alloc(func) || args.iter().any(body_uses_array_alloc)
        }
        ExprKind::If { cond, then, els } => {
            body_uses_array_alloc(cond) || body_uses_array_alloc(then) || body_uses_array_alloc(els)
        }
        ExprKind::Let { value, body, .. }
        | ExprKind::Reset { value, body, .. }
        | ExprKind::LetMany { value, body, .. } => {
            body_uses_array_alloc(value) || body_uses_array_alloc(body)
        }
        ExprKind::DataTag { base, .. } | ExprKind::DataField { base, .. } => {
            body_uses_array_alloc(base)
        }
        ExprKind::FreeReuse { body, .. }
        | ExprKind::Dup { body, .. }
        | ExprKind::Drop { body, .. }
        | ExprKind::Join { body, .. }
        | ExprKind::HoleStart { body, .. } => body_uses_array_alloc(body),
        ExprKind::HoleFill { cell, .. } => body_uses_array_alloc(cell),
        ExprKind::HoleClose { base, .. } => body_uses_array_alloc(base),
    }
}

/// The header and optional reuse token share the argument register budget
/// with the fields. Windows x64 has four slots; System V x64 and AArch64
/// have at least six.
fn compact_constructor(fields: usize, reuse: bool) -> Option<&'static str> {
    if cfg!(all(target_arch = "x86_64", target_os = "windows"))
        && fields + 1 + usize::from(reuse) > 4
    {
        return None;
    }
    match (fields, reuse) {
        (1, false) => Some("fai_make_compact1"),
        (2, false) => Some("fai_make_compact2"),
        (3, false) => Some("fai_make_compact3"),
        (4, false) => Some("fai_make_compact4"),
        (1, true) => Some("fai_reuse_compact1"),
        (2, true) => Some("fai_reuse_compact2"),
        (3, true) => Some("fai_reuse_compact3"),
        (4, true) => Some("fai_reuse_compact4"),
        _ => None,
    }
}

/// Whether the bounded data construction fits an exposed pooled size class.
fn inline_data_fields(count: usize) -> bool {
    (1..=8).contains(&count) && rt::DATA_FIELDS_OFFSET + count * 8 <= rt::MAX_POOLED_SIZE
}

fn body_uses_small_data_alloc(e: &CExpr) -> bool {
    match &e.kind {
        ExprKind::MakeData { args, reuse, niche, .. } => {
            (reuse.is_none() && niche.is_none() && inline_data_fields(args.len()))
                || args.iter().any(body_uses_small_data_alloc)
        }
        ExprKind::Prim { args, .. }
        | ExprKind::Foreign { args, .. }
        | ExprKind::Recur { args }
        | ExprKind::Spread { components: args } => args.iter().any(body_uses_small_data_alloc),
        ExprKind::App { func, args, .. } => {
            body_uses_small_data_alloc(func) || args.iter().any(body_uses_small_data_alloc)
        }
        ExprKind::If { cond, then, els } => {
            body_uses_small_data_alloc(cond)
                || body_uses_small_data_alloc(then)
                || body_uses_small_data_alloc(els)
        }
        ExprKind::Let { value, body, .. }
        | ExprKind::Reset { value, body, .. }
        | ExprKind::LetMany { value, body, .. } => {
            body_uses_small_data_alloc(value) || body_uses_small_data_alloc(body)
        }
        ExprKind::DataTag { base, .. }
        | ExprKind::DataField { base, .. }
        | ExprKind::HoleClose { base, .. } => body_uses_small_data_alloc(base),
        ExprKind::FreeReuse { body, .. }
        | ExprKind::Dup { body, .. }
        | ExprKind::Drop { body, .. }
        | ExprKind::Join { body, .. }
        | ExprKind::HoleStart { body, .. } => body_uses_small_data_alloc(body),
        ExprKind::HoleFill { cell, .. } => body_uses_small_data_alloc(cell),
        ExprKind::Lit(_)
        | ExprKind::Local(_)
        | ExprKind::Global(_)
        | ExprKind::MakeClosure { .. }
        | ExprKind::Error => false,
    }
}

/// How an inlined `Dup` of a known-typed local increments its reference count.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DupPlan {
    /// An immediate carries no reference count: nothing to do.
    NoOp,
    /// Increment in place, guarded by an immediate tag-check unless `tag_check`
    /// is `false` (a statically always-boxed value).
    Incr {
        /// Whether to guard the increment with an immediate tag-check.
        tag_check: bool,
    },
}

/// How an inlined `Drop` of a known-typed local releases it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DropPlan {
    /// An immediate carries no reference count: nothing to do.
    NoOp,
    /// A fixed-shape record/tuple (always boxed): unroll its per-field release.
    Fixed(Vec<FieldDrop>),
    /// A boxed scalar or reference-free array: decrement and, when dead, free directly.
    Leaf {
        /// Whether to guard with an immediate tag-check (true for `Int`).
        tag_check: bool,
    },
    /// A variable-shape data cell (List/union/interface/closure/wide record):
    /// decrement and, when dead, release its children via the runtime, then free.
    Data {
        /// Whether to guard with an immediate tag-check (true for List/union).
        tag_check: bool,
    },
    /// An unknown type: tag-check, then dispatch boxed values to the runtime drop.
    Runtime,
}

/// A fast-path integer operation whose result of two immediates can exceed the
/// 63-bit immediate range, so its re-tag is guarded by an overflow check.
#[derive(Clone, Copy)]
enum FitsOp {
    Add,
    Sub,
    Mul,
    Shl,
    /// Arithmetic (sign-extending) shift right.
    Shr,
    /// Logical (zero-filling) shift right.
    Ushr,
}

/// A fast-path bitwise operation whose result of two immediates always fits the
/// immediate, so its re-tag needs no overflow check.
#[derive(Clone, Copy)]
enum BitOp {
    And,
    Or,
    Xor,
}

/// An unboxed `f64` arithmetic operation.
#[derive(Clone, Copy)]
enum FloatBinop {
    Add,
    Sub,
    Mul,
    Div,
}

/// How a data cell's field is released by an inlined drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldDrop {
    /// A statically-immediate field (no reference count): nothing to release.
    Immediate,
    /// A Float, polymorphic, or opaque field: its descriptor decides whether the
    /// slot is raw (no release) or uniform (release its value).
    Dynamic,
    /// A possibly-boxed field: released with a runtime drop (a no-op at runtime if
    /// it turns out to be immediate, e.g. a small `Int`).
    Boxed,
}

/// The most boxed fields an inlined drop will release before falling back to the
/// runtime path. Each boxed field emits a load and a drop call, so capping the
/// count bounds generated-code growth (the runtime loop handles any width in
/// fixed code); immediate fields are free to skip and do not count.
const MAX_INLINE_DROP_BOXED_FIELDS: usize = 8;

/// If `ty` is a monomorphic, fixed-shape data cell — a non-empty **closed**
/// record or a **tuple** — returns each field's [`FieldDrop`] class in heap
/// layout order (records sorted by label, tuples positional), so the cell's drop
/// can be inlined. Returns `None` for anything whose runtime shape is not a fixed
/// boxed cell of statically-known arity: open (row-polymorphic) records, the
/// empty record (an immediate), discriminated unions and `List` (the field count
/// varies by constructor), interfaces, and the scalar/immediate/function types.
///
/// Also returns `None` when more than `max_boxed` fields are boxed, leaving wide
/// cells to the runtime path.
fn fixed_shape_drop(ty: &Ty, max_boxed: usize) -> Option<Vec<FieldDrop>> {
    let fields: Vec<FieldDrop> = match ty {
        Ty::Tuple(elems) => elems.iter().map(field_drop).collect(),
        // A closed record is exactly its listed fields; an open one has an unknown
        // tail, and an empty one is a tagged immediate (no heap cell).
        Ty::Record(row) if row.tail == RowEnd::Closed && !row.fields.is_empty() => {
            row.fields.iter().map(|(_, t)| field_drop(t)).collect()
        }
        _ => return None,
    };
    let boxed = fields.iter().filter(|c| !matches!(c, FieldDrop::Immediate)).count();
    if boxed > max_boxed { None } else { Some(fields) }
}

/// Classifies a field type for an inlined drop. Possible Float fields need a
/// descriptor check unless their construction proves the physical layout;
/// other uniform fields release their value, and immediate fields need no drop.
fn field_drop(ty: &Ty) -> FieldDrop {
    if is_immediate_ty(ty) {
        FieldDrop::Immediate
    } else if may_use_scalar_slot(ty) {
        FieldDrop::Dynamic
    } else {
        FieldDrop::Boxed
    }
}

/// Whether a field could physically contain a Float after instantiation or
/// opacity erasure. Built-in containers and structural aggregates are cells,
/// while an opaque alias may itself hide a scalar representation.
fn may_use_scalar_slot(ty: &Ty) -> bool {
    match ty {
        Ty::Con(Con::Float) | Ty::Var(_) | Ty::Adt(_) | Ty::EffectArg(_) | Ty::Error => true,
        Ty::App(head, _) => may_use_scalar_slot(head),
        _ => false,
    }
}

#[cfg(test)]
mod classifier_tests {
    //! Unit tests for [`fixed_shape_drop`] — which static types the inlined-drop
    //! classifier recognizes as fixed-shape data cells, and how it classifies and
    //! width-caps their fields. One focused `#[test]` per case.

    use fai_resolve::AdtRef;
    use fai_span::SourceId;
    use fai_syntax::Symbol;
    use fai_types::{Con, RecordRow, RowEnd, RowVarId, Ty};

    use super::{
        AggField, DropPlan, FieldDrop, drop_class, fixed_shape_drop, inline_aggregate_fields,
    };

    use FieldDrop::{Boxed, Immediate};

    /// A high cap, so width never interferes with shape-recognition cases.
    const WIDE: usize = 64;

    #[test]
    fn boolean_arrays_release_without_a_child_scan() {
        assert_eq!(drop_class(&Ty::array(Ty::bool())), DropPlan::Leaf { tag_check: false });
    }

    #[test]
    fn raw_float_arrays_release_without_a_child_scan() {
        assert_eq!(
            drop_class(&Ty::array(Ty::Con(Con::Float))),
            DropPlan::Leaf { tag_check: false }
        );
    }

    #[test]
    fn full_width_integer_arrays_keep_their_child_scan() {
        assert_eq!(drop_class(&Ty::array(Ty::int())), DropPlan::Data { tag_check: false });
    }

    #[test]
    fn arrays_of_reference_free_arrays_still_own_their_children() {
        assert_eq!(
            drop_class(&Ty::array(Ty::array(Ty::bool()))),
            DropPlan::Data { tag_check: false }
        );
    }

    fn closed_record(fields: &[(&str, Ty)]) -> Ty {
        Ty::Record(RecordRow {
            fields: fields.iter().map(|(l, t)| (Symbol::intern(l), t.clone())).collect(),
            tail: RowEnd::Closed,
        })
    }

    fn open_record(fields: &[(&str, Ty)]) -> Ty {
        Ty::Record(RecordRow {
            fields: fields.iter().map(|(l, t)| (Symbol::intern(l), t.clone())).collect(),
            tail: RowEnd::Open(RowVarId(0)),
        })
    }

    fn adt(name: &str) -> Ty {
        Ty::Adt(AdtRef::new(SourceId::new(0), Symbol::intern(name)))
    }

    #[test]
    fn tuple_is_a_fixed_shape() {
        let ty = Ty::Tuple(vec![Ty::bool(), Ty::Con(Con::String)]);
        assert_eq!(fixed_shape_drop(&ty, WIDE), Some(vec![Immediate, Boxed]));
    }

    #[test]
    fn closed_record_classifies_fields_in_layout_order() {
        // Fields are stored sorted by label (the heap layout); the classes line up
        // with that order, not source order.
        let ty = closed_record(&[("a", Ty::bool()), ("b", Ty::Con(Con::String))]);
        assert_eq!(fixed_shape_drop(&ty, WIDE), Some(vec![Immediate, Boxed]));
    }

    #[test]
    fn single_field_closed_record_is_a_fixed_shape() {
        let ty = closed_record(&[("x", Ty::Con(Con::String))]);
        assert_eq!(fixed_shape_drop(&ty, WIDE), Some(vec![Boxed]));
    }

    #[test]
    fn mixed_record_classifies_each_field() {
        // `Int` counts as boxed (it overflow-boxes), so it is released, not skipped.
        let ty = closed_record(&[("a", Ty::bool()), ("b", Ty::int()), ("c", Ty::Con(Con::String))]);
        assert_eq!(fixed_shape_drop(&ty, WIDE), Some(vec![Immediate, Boxed, Boxed]));
    }

    #[test]
    fn nested_record_field_is_boxed_not_recursed() {
        // The inner record is itself a fixed shape, but a field is never recursed
        // into: it is released as one boxed child (via the runtime drop).
        let inner = closed_record(&[("x", Ty::int())]);
        let ty = closed_record(&[("inner", inner)]);
        assert_eq!(fixed_shape_drop(&ty, WIDE), Some(vec![Boxed]));
    }

    #[test]
    fn open_record_is_not_specialized() {
        // A row-polymorphic tail means an unknown field count.
        let ty = open_record(&[("a", Ty::int())]);
        assert_eq!(fixed_shape_drop(&ty, WIDE), None);
    }

    #[test]
    fn empty_closed_record_is_not_specialized() {
        // An empty record is a tagged immediate, not a heap cell.
        let ty = closed_record(&[]);
        assert_eq!(fixed_shape_drop(&ty, WIDE), None);
    }

    #[test]
    fn discriminated_union_is_not_specialized() {
        // A union's field count varies by constructor, so it has no fixed shape.
        assert_eq!(fixed_shape_drop(&adt("Shape"), WIDE), None);
        // …including when applied to type arguments (`Option Int`).
        let applied = Ty::App(adt("Option").into(), Ty::int().into());
        assert_eq!(fixed_shape_drop(&applied, WIDE), None);
    }

    #[test]
    fn list_is_not_specialized() {
        assert_eq!(fixed_shape_drop(&Ty::list(Ty::int()), WIDE), None);
    }

    #[test]
    fn string_is_not_specialized() {
        // A boxed leaf, but not a data cell with addressable fields.
        assert_eq!(fixed_shape_drop(&Ty::Con(Con::String), WIDE), None);
    }

    #[test]
    fn int_is_not_specialized() {
        assert_eq!(fixed_shape_drop(&Ty::int(), WIDE), None);
    }

    #[test]
    fn immediate_scalar_is_not_specialized() {
        // Immediates are handled by `is_immediate_ty`, not the cell classifier.
        assert_eq!(fixed_shape_drop(&Ty::bool(), WIDE), None);
    }

    #[test]
    fn type_variable_is_not_specialized() {
        assert_eq!(fixed_shape_drop(&Ty::Var(fai_types::TyVarId(0)), WIDE), None);
    }

    #[test]
    fn function_type_is_not_specialized() {
        assert_eq!(fixed_shape_drop(&Ty::arrow(Ty::int(), Ty::int()), WIDE), None);
    }

    #[test]
    fn width_threshold_rejects_too_many_boxed_fields() {
        let three = Ty::Tuple(vec![Ty::Con(Con::String); 3]);
        assert_eq!(fixed_shape_drop(&three, 2), None, "3 boxed > cap of 2");
        let two = Ty::Tuple(vec![Ty::Con(Con::String); 2]);
        assert!(fixed_shape_drop(&two, 2).is_some(), "2 boxed is within the cap");
    }

    #[test]
    fn width_threshold_ignores_immediate_fields() {
        // Many immediate fields plus a couple of boxed ones: only the boxed count
        // is capped, so a wide all-but-two-immediate record still specializes.
        let mut fields: Vec<(&str, Ty)> =
            vec![("aa", Ty::bool()), ("bb", Ty::bool()), ("cc", Ty::bool()), ("dd", Ty::bool())];
        fields.push(("ee", Ty::Con(Con::String)));
        fields.push(("ff", Ty::Con(Con::String)));
        let ty = closed_record(&fields);
        assert_eq!(
            fixed_shape_drop(&ty, 2),
            Some(vec![Immediate, Immediate, Immediate, Immediate, Boxed, Boxed])
        );
    }

    // --- inline_aggregate_fields: which shapes get inline field-wise comparison --

    use AggField::{Boxed as AggBoxed, Immediate as AggImmediate, Int as AggInt};

    #[test]
    fn int_tuple_is_inline_comparable() {
        let ty = Ty::Tuple(vec![Ty::int(), Ty::int()]);
        assert_eq!(inline_aggregate_fields(&ty, WIDE), Some(vec![AggInt, AggInt]));
    }

    #[test]
    fn record_inline_classes_follow_stored_layout_order() {
        // A real record's fields are stored sorted by label (the heap layout); the
        // classifier reads them in that stored order. Fields supplied here in label
        // order (`a` before `b`) yield classes in the same order.
        let ty = closed_record(&[("a", Ty::bool()), ("b", Ty::int())]);
        assert_eq!(inline_aggregate_fields(&ty, WIDE), Some(vec![AggImmediate, AggInt]));
    }

    #[test]
    fn mixed_immediate_int_boxed_tuple_classifies_each_field() {
        let ty = Ty::Tuple(vec![Ty::bool(), Ty::int(), Ty::Con(Con::String)]);
        assert_eq!(inline_aggregate_fields(&ty, WIDE), Some(vec![AggImmediate, AggInt, AggBoxed]));
    }

    #[test]
    fn direct_float_field_is_not_inline_comparable() {
        // A monomorphic Float field is a raw-bits slot: not inline-eligible.
        let ty = Ty::Tuple(vec![Ty::Con(Con::Float), Ty::int()]);
        assert_eq!(inline_aggregate_fields(&ty, WIDE), None);
    }

    #[test]
    fn nested_aggregate_field_stays_boxed_and_eligible() {
        // A nested tuple is a pointer slot (compared via the structural call), so
        // the outer shape is still eligible.
        let inner = Ty::Tuple(vec![Ty::int(), Ty::int()]);
        let ty = Ty::Tuple(vec![inner, Ty::int()]);
        assert_eq!(inline_aggregate_fields(&ty, WIDE), Some(vec![AggBoxed, AggInt]));
    }

    #[test]
    fn nested_float_aggregate_field_stays_eligible_as_boxed() {
        // A nested Float-bearing aggregate is a pointer slot, so the outer shape is
        // eligible and the nested field is compared structurally (descriptor-driven).
        let inner = Ty::Tuple(vec![Ty::Con(Con::Float), Ty::Con(Con::Float)]);
        let ty = Ty::Tuple(vec![Ty::int(), inner]);
        assert_eq!(inline_aggregate_fields(&ty, WIDE), Some(vec![AggInt, AggBoxed]));
    }

    #[test]
    fn type_variable_field_requires_descriptor_aware_comparison() {
        // A concrete producer may have put a raw Float in this generic field.
        let ty = Ty::Tuple(vec![Ty::Var(fai_types::TyVarId(0)), Ty::int()]);
        assert_eq!(inline_aggregate_fields(&ty, WIDE), None);
    }

    #[test]
    fn erased_field_is_not_inline_comparable() {
        let ty = Ty::Tuple(vec![Ty::Error, Ty::int()]);
        assert_eq!(inline_aggregate_fields(&ty, WIDE), None);
    }

    #[test]
    fn open_record_is_not_inline_comparable() {
        let ty = open_record(&[("a", Ty::int())]);
        assert_eq!(inline_aggregate_fields(&ty, WIDE), None);
    }

    #[test]
    fn empty_record_is_not_inline_comparable() {
        assert_eq!(inline_aggregate_fields(&closed_record(&[]), WIDE), None);
    }

    #[test]
    fn non_aggregate_is_not_inline_comparable() {
        assert_eq!(inline_aggregate_fields(&Ty::int(), WIDE), None);
        assert_eq!(inline_aggregate_fields(&Ty::list(Ty::int()), WIDE), None);
        assert_eq!(inline_aggregate_fields(&adt("Color"), WIDE), None);
    }

    #[test]
    fn width_over_cap_is_not_inline_comparable() {
        let three = Ty::Tuple(vec![Ty::int(); 3]);
        assert_eq!(inline_aggregate_fields(&three, 2), None, "3 fields > cap of 2");
        assert!(inline_aggregate_fields(&three, 3).is_some(), "3 fields within cap of 3");
    }
}

#[cfg(test)]
mod wire_projection_proptests {
    //! The worker (`fai run`/`fai test`) compiles definitions reconstructed from
    //! the wire bundle, where each node's type is a marker rebuilt from its
    //! [`fai_core::wire::WireTy`] projection. These tests pin the safety-critical
    //! invariant: that round-trip preserves every classification code generation
    //! makes from a type — the inlined dup/drop strategy and the prim borrow
    //! decision — so the worker emits the same reference-count code as the warm
    //! in-process path. A divergence here is a memory-safety bug.

    use std::sync::Arc;

    use fai_core::ir::Prim;
    use fai_core::wire::{project_ty, reconstruct_ty};
    use fai_resolve::{AdtRef, InterfaceRef};
    use fai_span::SourceId;
    use fai_syntax::Symbol;
    use fai_types::{Con, RecordRow, RowEnd, RowVarId, Ty, TyVarId};
    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::{AGG_FIELD_CAP, drop_class, dup_class, inline_aggregate_fields};

    fn adt() -> Ty {
        Ty::Adt(AdtRef::new(SourceId::new(0), Symbol::intern("T")))
    }

    /// A strategy generating types across every code-generation class, including
    /// nested tuples/records and open/closed rows.
    fn arb_ty() -> impl Strategy<Value = Ty> {
        let leaf = prop_oneof![
            Just(Ty::Unit),
            Just(Ty::Con(Con::Int)),
            Just(Ty::Con(Con::Float)),
            Just(Ty::Con(Con::Bool)),
            Just(Ty::Con(Con::String)),
            Just(Ty::Con(Con::Char)),
            Just(Ty::Var(TyVarId(0))),
            Just(Ty::Error),
            Just(adt()),
            Just(Ty::Interface(InterfaceRef::new(SourceId::new(0), Symbol::intern("I")))),
        ];
        leaf.prop_recursive(3, 32, 4, |inner| {
            prop_oneof![
                vec(inner.clone(), 2..4).prop_map(Ty::Tuple),
                (vec(inner.clone(), 0..4), any::<bool>()).prop_map(|(tys, closed)| {
                    let fields = tys
                        .into_iter()
                        .enumerate()
                        .map(|(i, t)| (Symbol::intern(&format!("f{i}")), t))
                        .collect();
                    let tail = if closed { RowEnd::Closed } else { RowEnd::Open(RowVarId(0)) };
                    Ty::Record(RecordRow { fields, tail })
                }),
                inner.clone().prop_map(Ty::list),
                inner.clone().prop_map(Ty::array),
                inner.clone().prop_map(|a| Ty::App(Arc::new(adt()), Arc::new(a))),
                (inner.clone(), inner.clone()).prop_map(|(a, b)| Ty::arrow(a, b)),
            ]
        })
    }

    proptest! {
        #[test]
        fn round_trip_preserves_codegen_classification(ty in arb_ty()) {
            let round = reconstruct_ty(&project_ty(&ty));
            prop_assert_eq!(drop_class(&ty), drop_class(&round), "drop class for {:?}", ty);
            prop_assert_eq!(dup_class(&ty), dup_class(&round), "dup class for {:?}", ty);
            // The prim borrow decision (e.g. structural equality) is re-derived from
            // the operand type, so the projection must preserve it too.
            prop_assert_eq!(
                Prim::Eq.borrows_operand(&ty),
                Prim::Eq.borrows_operand(&round),
                "borrow decision for {:?}",
                ty
            );
            // The inline-aggregate comparison decision is re-derived from the
            // operand type, so the projection must preserve it: the worker (which
            // compiles from the wire form) must emit the same comparison code as the
            // warm path, or the object cache would be non-deterministic.
            prop_assert_eq!(
                inline_aggregate_fields(&ty, AGG_FIELD_CAP),
                inline_aggregate_fields(&round, AGG_FIELD_CAP),
                "inline-aggregate classification for {:?}",
                ty
            );
        }
    }
}
