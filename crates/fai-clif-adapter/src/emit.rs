//! Construct Cranelift functions from validated block-local SSA for object and JIT modules.

pub(crate) mod rebind;

use std::collections::BTreeMap;

use cranelift_codegen::Context;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::immediates::Ieee64;
use cranelift_codegen::ir::{
    AbiParam, BlockArg, GlobalValueData, InstBuilder, MemFlags, Signature, StackSlot,
    StackSlotData, StackSlotKind, TrapCode, Type, Value, types,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::{isa, verify_function};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{
    DataDescription, DataId, FuncId, FuncOrDataId, Linkage, Module, ModuleReloc,
    default_libcall_names,
};
use cranelift_object::{ObjectBuilder, ObjectModule};
use rayon::prelude::*;
use target_lexicon::{DeploymentTarget, OperatingSystem, Triple};

use crate::cache::{Cache, Unit};
use crate::ir::{Batch, Binary, Exit, Fault, Function, Op, Result, Ty};

#[derive(Default)]
struct Symbols<'a> {
    functions: BTreeMap<&'a str, FuncId>,
    data: BTreeMap<&'a str, DataId>,
}

fn machine(ty: Ty) -> Type {
    match ty {
        Ty::I8 => types::I8,
        Ty::I16 => types::I16,
        Ty::I32 => types::I32,
        Ty::I64 => types::I64,
        Ty::F64 => types::F64,
    }
}

fn signature(module: &impl Module, params: &[Ty], returns: &[Ty]) -> Signature {
    let mut sig = module.make_signature();
    let param = |&ty| AbiParam::new(machine(ty));
    sig.params.extend(params.iter().map(param));
    sig.returns.extend(returns.iter().map(param));
    sig
}

fn direct_signature(module: &impl Module, spec: &crate::ir::Signature) -> Signature {
    let mut sig = signature(module, &spec.params, &spec.returns);
    if spec.tail {
        sig.call_conv = isa::CallConv::Tail;
    }
    sig
}

fn binary(builder: &mut FunctionBuilder<'_>, op: Binary, a: Value, b: Value) -> Value {
    let float = builder.func.dfg.value_type(a) == types::F64;
    let ins = builder.ins();
    match op {
        Binary::Add if float => ins.fadd(a, b),
        Binary::Sub if float => ins.fsub(a, b),
        Binary::Mul if float => ins.fmul(a, b),
        Binary::Div if float => ins.fdiv(a, b),
        Binary::Add => ins.iadd(a, b),
        Binary::Sub => ins.isub(a, b),
        Binary::Mul => ins.imul(a, b),
        Binary::Div => ins.sdiv(a, b),
        Binary::Rem => ins.srem(a, b),
        Binary::And => ins.band(a, b),
        Binary::Or => ins.bor(a, b),
        Binary::Xor => ins.bxor(a, b),
        Binary::Shl => ins.ishl(a, b),
        Binary::Shr => ins.sshr(a, b),
        Binary::Ushr => ins.ushr(a, b),
        Binary::Eq => ins.icmp(IntCC::Equal, a, b),
        Binary::Ne => ins.icmp(IntCC::NotEqual, a, b),
        Binary::Lt => ins.icmp(IntCC::SignedLessThan, a, b),
        Binary::Le => ins.icmp(IntCC::SignedLessThanOrEqual, a, b),
        Binary::Gt => ins.icmp(IntCC::SignedGreaterThan, a, b),
        Binary::Ge => ins.icmp(IntCC::SignedGreaterThanOrEqual, a, b),
        Binary::Ult => ins.icmp(IntCC::UnsignedLessThan, a, b),
    }
}

fn arguments(indices: &[usize], values: &[Value]) -> Vec<Value> {
    indices.iter().map(|&i| values[i]).collect()
}

fn immediate(
    builder: &mut FunctionBuilder<'_>,
    op: crate::ir::Immediate,
    x: Value,
    n: i64,
) -> Value {
    use crate::ir::Immediate as Imm;

    let ins = builder.ins();
    match op {
        Imm::Add => ins.iadd_imm(x, n),
        Imm::And => ins.band_imm(x, n),
        Imm::Or => ins.bor_imm(x, n),
        Imm::Xor => ins.bxor_imm(x, n),
        Imm::Shl => ins.ishl_imm(x, n),
        Imm::Shr => ins.sshr_imm(x, n),
        Imm::Ushr => ins.ushr_imm(x, n),
        Imm::Eq => ins.icmp_imm(IntCC::Equal, x, n),
        Imm::Ne => ins.icmp_imm(IntCC::NotEqual, x, n),
        Imm::Lt => ins.icmp_imm(IntCC::SignedLessThan, x, n),
        Imm::Le => ins.icmp_imm(IntCC::SignedLessThanOrEqual, x, n),
        Imm::Gt => ins.icmp_imm(IntCC::SignedGreaterThan, x, n),
        Imm::Ge => ins.icmp_imm(IntCC::SignedGreaterThanOrEqual, x, n),
    }
}

fn operation(
    module: &mut impl Module,
    symbols: &Symbols<'_>,
    builder: &mut FunctionBuilder<'_>,
    slots: &[StackSlot],
    values: &mut Vec<Value>,
    op: &Op,
) {
    let word = match op {
        Op::Cold => return,
        Op::Const(Ty::F64, bits) => builder.ins().f64const(Ieee64::with_bits(*bits as u64)),
        Op::Const(ty, n) => builder.ins().iconst(machine(*ty), *n),
        Op::Bin(op, a, b) => binary(builder, *op, values[*a], values[*b]),
        Op::Imm(op, id, n) => immediate(builder, *op, values[*id], *n),
        Op::Select(flag, yes, no) => builder.ins().select(values[*flag], values[*yes], values[*no]),
        Op::AddOverflow(left, right) => {
            let (sum, overflow) = builder.ins().sadd_overflow(values[*left], values[*right]);
            values.extend([sum, overflow]);
            return;
        }
        Op::SubOverflow(left, right) => {
            let (difference, overflow) = builder.ins().ssub_overflow(values[*left], values[*right]);
            values.extend([difference, overflow]);
            return;
        }
        Op::SignedToFloat(id) => builder.ins().fcvt_from_sint(types::F64, values[*id]),
        Op::TruncateSigned(id) => builder.ins().fcvt_to_sint_sat(types::I64, values[*id]),
        Op::SquareRoot(id) => builder.ins().sqrt(values[*id]),
        Op::ExtendByte(id) => builder.ins().uextend(types::I64, values[*id]),
        Op::Load(ty, pointer, offset) => {
            builder.ins().load(machine(*ty), MemFlags::new(), values[*pointer], *offset)
        }
        Op::Readonly(pointer, offset) => builder.ins().load(
            types::I64,
            MemFlags::new().with_readonly(),
            values[*pointer],
            *offset,
        ),
        Op::LoadByte(pointer, offset) => {
            builder.ins().uload8(types::I64, MemFlags::new(), values[*pointer], *offset)
        }
        Op::AtomicLoad(address) => {
            builder.ins().atomic_load(types::I64, MemFlags::new(), values[*address])
        }
        Op::Store(source, address, offset) | Op::StoreInBounds(source, address, offset) => {
            let flags = if matches!(op, Op::StoreInBounds(..)) {
                MemFlags::new().with_notrap()
            } else {
                MemFlags::new()
            };
            builder.ins().store(flags, values[*source], values[*address], *offset);
            return;
        }
        Op::StackStore(source, slot, offset) => {
            builder.ins().stack_store(values[*source], slots[*slot], *offset);
            return;
        }
        Op::Stack(slot) => builder.ins().stack_addr(types::I64, slots[*slot], 0),
        Op::Address(name) => {
            if let Some(&id) = symbols.functions.get(name.as_str()) {
                let function = module.declare_func_in_func(id, builder.func);
                builder.ins().func_addr(types::I64, function)
            } else {
                let data = module.declare_data_in_func(symbols.data[name.as_str()], builder.func);
                builder.ins().symbol_value(types::I64, data)
            }
        }
        Op::Call(name, indices) => {
            let function =
                module.declare_func_in_func(symbols.functions[name.as_str()], builder.func);
            let call = builder.ins().call(function, &arguments(indices, values));
            values.extend(builder.inst_results(call));
            return;
        }
        Op::Indirect(pointer, params, returns, indices) => {
            let sig = builder.import_signature(signature(module, params, returns));
            let call =
                builder.ins().call_indirect(sig, values[*pointer], &arguments(indices, values));
            values.extend(builder.inst_results(call));
            return;
        }
        Op::Bitcast(ty, id) => builder.ins().bitcast(machine(*ty), MemFlags::new(), values[*id]),
    };
    values.push(word);
}

fn function(
    module: &mut impl Module,
    symbols: &Symbols<'_>,
    f: &Function,
    absolute: bool,
    inspection: Option<&mut Vec<String>>,
) -> Result<Context> {
    let mut ctx = module.make_context();
    ctx.func.signature = direct_signature(module, &f.signature);
    let mut context = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut ctx.func, &mut context);
    let slots: Vec<_> = f
        .slots
        .iter()
        .map(|&size| {
            builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                size,
                3,
            ))
        })
        .collect();
    let mut blocks = Vec::with_capacity(f.blocks.len());
    for block in &f.blocks {
        let id = builder.create_block();
        if matches!(block.ops.first(), Some(Op::Cold)) {
            builder.set_cold_block(id);
        }
        for &param in &block.params {
            builder.append_block_param(id, machine(param));
        }
        blocks.push(id);
    }
    for (&id, block) in blocks.iter().zip(&f.blocks) {
        builder.switch_to_block(id);
        let mut values = builder.block_params(id).to_vec();
        for op in &block.ops {
            operation(module, symbols, &mut builder, &slots, &mut values, op);
        }
        let edge =
            |args: &[usize]| args.iter().map(|&i| BlockArg::Value(values[i])).collect::<Vec<_>>();
        match &block.exit {
            Exit::Return(ids) => {
                builder.ins().return_(&arguments(ids, &values));
            }
            Exit::Jump((target, args)) => {
                builder.ins().jump(blocks[*target], &edge(args));
            }
            Exit::Branch(test, (yes, a), (no, b)) => {
                builder.ins().brif(values[*test], blocks[*yes], &edge(a), blocks[*no], &edge(b));
            }
            Exit::Trap => {
                builder.ins().trap(TrapCode::unwrap_user(1));
            }
        }
    }
    builder.seal_all_blocks();
    builder.finalize();
    if absolute {
        // Even non-PIC references to nearby symbols can still use page
        // relocations unavailable in Cranelift's ARM64 COFF writer. Use
        // ADDR64 address slots for local symbols as well as imports.
        for global in ctx.func.global_values.values_mut() {
            if let GlobalValueData::Symbol { colocated, .. } = global {
                *colocated = false;
            }
        }
        for reference in ctx.func.dfg.ext_funcs.values_mut() {
            reference.colocated = false;
        }
    }
    verify_function(&ctx.func, module.isa()).map_err(Fault::new)?;
    // Record the verified function before legalization, at the same point
    // used by the Rust backend's instruction assertions.
    if let Some(list) = inspection {
        list.push(ctx.func.display().to_string());
    }
    Ok(ctx)
}

fn linkage(export: bool) -> Linkage {
    if export { Linkage::Export } else { Linkage::Local }
}

pub(crate) fn isa(target: Triple, pic: bool, opt_level: &str) -> Result<isa::OwnedTargetIsa> {
    let mut flags = settings::builder();
    flags.set("is_pic", if pic { "true" } else { "false" }).map_err(Fault::new)?;
    flags.set("use_colocated_libcalls", "false").map_err(Fault::new)?;
    flags.set("opt_level", opt_level).map_err(Fault::new)?;
    flags.set("log2_min_function_alignment", "6").map_err(Fault::new)?;
    isa::lookup(target).map_err(Fault::new)?.finish(settings::Flags::new(flags)).map_err(Fault::new)
}

/// Record the unrelocated contents of each definition in installation order.
pub(crate) trait Recorder {
    fn record(&mut self, id: FuncOrDataId, align: u64, bytes: &[u8], links: &[ModuleReloc]);
}

/// Private symbols are local to a native object. Give them independent identities
/// when multiple units share one in-memory module.
fn declarations<'a>(
    module: &mut impl Module,
    batch: &'a Batch,
    anonymous: bool,
    recorder: &mut Option<&mut dyn Recorder>,
) -> Result<Symbols<'a>> {
    let mut symbols = Symbols::default();
    let externs = batch.imports.iter().map(|s| (s, Linkage::Import));
    let definitions = batch.functions.iter().map(|f| (&f.signature, linkage(f.export)));
    for (sig, visibility) in externs.chain(definitions) {
        let signature = direct_signature(module, sig);
        let id = if anonymous && visibility == Linkage::Local {
            module.declare_anonymous_function(&signature)
        } else {
            module.declare_function(&sig.name, visibility, &signature)
        }
        .map_err(Fault::new)?;
        symbols.functions.insert(&sig.name, id);
    }
    for name in &batch.data_imports {
        let id = module.declare_data(name, Linkage::Import, false, false).map_err(Fault::new)?;
        symbols.data.insert(name, id);
    }
    for data in &batch.data {
        let id = if anonymous && !data.export {
            module.declare_anonymous_data(data.writable, false)
        } else {
            module.declare_data(&data.name, linkage(data.export), data.writable, false)
        }
        .map_err(Fault::new)?;
        symbols.data.insert(&data.name, id);
    }
    for data in &batch.data {
        let mut desc = DataDescription::new();
        desc.define(data.bytes.clone().into_boxed_slice());
        desc.set_align(data.align);
        for (offset, name) in &data.relocations {
            if let Some(&id) = symbols.functions.get(name.as_str()) {
                let reference = module.declare_func_in_data(id, &mut desc);
                desc.write_function_addr(*offset, reference);
            } else {
                let reference = module.declare_data_in_data(symbols.data[name.as_str()], &mut desc);
                desc.write_data_addr(*offset, reference, 0);
            }
        }
        let id = symbols.data[data.name.as_str()];
        module.define_data(id, &desc).map_err(Fault::new)?;
        if let Some(writer) = recorder {
            let links =
                desc.all_relocs(cranelift_codegen::binemit::Reloc::Abs8).collect::<Vec<_>>();
            writer.record(FuncOrDataId::Data(id), data.align, &data.bytes, &links);
        }
    }
    Ok(symbols)
}

struct Pending<'a> {
    id: FuncId,
    name: &'a str,
    input: Translation,
}

enum Translation {
    Compile(Box<Context>, Option<rebind::Slot>),
    Rebind(rebind::Code),
}

// Register machine code in declaration order so a scheduling decision
// cannot change symbol resolution or which error reaches the caller.
fn compile_group(
    module: &mut impl Module,
    pending: &mut Vec<Pending<'_>>,
    mut cache: Option<&mut Cache>,
    recorder: &mut Option<&mut dyn Recorder>,
) -> Result<()> {
    let isa = module.isa();
    let compile = |job: &mut Pending<'_>| {
        let Translation::Compile(context, _) = &mut job.input else { return Ok(None) };
        let mut control = ControlPlane::default();
        if let Some(saved) = cache.as_deref() {
            let mut entry = saved.lookup();
            context
                .compile_with_cache(isa, &mut entry, &mut control)
                .map_err(|e| Fault::new(e.inner).at(job.name))?;
            Ok(entry.addition)
        } else {
            context.compile(isa, &mut control).map_err(|e| Fault::new(e.inner).at(job.name))?;
            Ok(None)
        }
    };
    let results: Vec<Result<_>> = if pending.len() < 8 {
        pending.iter_mut().map(compile).collect()
    } else {
        pending.par_iter_mut().map(compile).collect()
    };
    for (job, result) in pending.drain(..).zip(results) {
        let addition = result?;
        let links;
        let (bytes, alignment, relocations) = match &job.input {
            Translation::Rebind(code) => (&code.bytes[..], code.alignment, &code.relocations),
            Translation::Compile(context, slot) => {
                let code = context.compiled_code().ok_or_else(|| {
                    Fault::new("missing machine code after successful compilation").at(job.name)
                })?;
                links = code
                    .buffer
                    .relocs()
                    .iter()
                    .map(|r| ModuleReloc::from_mach_reloc(r, &context.func, job.id))
                    .collect::<Vec<_>>();
                let alignment = u64::from(code.buffer.alignment);
                if let Some(cache) = cache.as_deref_mut() {
                    let saved = slot.as_ref().and_then(|slot| {
                        slot.save(cache, job.id, code.code_buffer(), alignment, &links)
                    });
                    if saved.is_none()
                        && let Some(addition) = addition
                    {
                        cache.add(addition);
                    }
                }
                (code.code_buffer(), alignment, &links)
            }
        };
        module
            .define_function_bytes(job.id, alignment, bytes, relocations)
            .map_err(|e| Fault::new(e).at(job.name))?;
        if let Some(writer) = recorder {
            writer.record(FuncOrDataId::Func(job.id), alignment, bytes, relocations);
        }
    }
    Ok(())
}

/// Validate the entire image before entering this path. A miss needs
/// Cranelift construction and verification before register allocation.
/// Bound retained compiler contexts by function count and input size.
pub(crate) fn jit(
    module: &mut impl Module,
    batches: &[Batch],
    units: &[Unit<'_>],
    mut cache: Option<&mut Cache>,
    mut recorder: Option<&mut dyn Recorder>,
) -> Result<()> {
    let mut pending = Vec::new();
    let mut work = 0;
    for (ordinal, batch) in batches.iter().enumerate() {
        let symbols = declarations(module, batch, true, &mut recorder)?;
        let unit = units.get(ordinal);
        let keys = unit.map(|u| rebind::BatchKeys::new(module, u.key, &symbols));
        let mut original = None;
        for (index, f) in batch.functions.iter().enumerate() {
            let name = f.signature.name.as_str();
            let id = symbols.functions[name];
            let slot = keys.as_ref().map(|keys| keys.at(index));
            let hit = slot.as_ref().and_then(|slot| slot.load(cache.as_ref()?, id));
            let input = if let Some(code) = hit {
                Translation::Rebind(code)
            } else {
                let f = if let Some(source) = unit.filter(|unit| unit.restored) {
                    if original.is_none() {
                        original = Some(source.original()?);
                    }
                    original
                        .as_ref()
                        .and_then(|batch| batch.functions.get(index))
                        .ok_or_else(|| Fault::new("missing original JIT function").at(name))?
                } else {
                    f
                };
                work += f.blocks.iter().map(|b| 1 + b.params.len() + b.ops.len()).sum::<usize>();
                let ctx = function(module, &symbols, f, false, None).map_err(|e| e.at(name))?;
                Translation::Compile(Box::new(ctx), slot)
            };
            pending.push(Pending { id, name, input });
            if pending.len() >= 128 || work >= 32_768 {
                compile_group(module, &mut pending, cache.as_deref_mut(), &mut recorder)?;
                work = 0;
            }
        }
    }
    compile_group(module, &mut pending, cache, &mut recorder)
}

pub(crate) fn object(batch: &Batch, inspection: Option<&mut Vec<String>>) -> Result<Vec<u8>> {
    object_for(target_lexicon::HOST, batch, inspection)
}

fn object_for(
    mut target: Triple,
    batch: &Batch,
    mut inspection: Option<&mut Vec<String>>,
) -> Result<Vec<u8>> {
    // Target-lexicon reports Darwin on a Mac. Mach-O requires the macOS
    // platform number in LC_BUILD_VERSION for the native linker.
    if let OperatingSystem::Darwin(version) = target.operating_system {
        target.operating_system = OperatingSystem::MacOSX(version.or(Some(DeploymentTarget {
            major: 11,
            minor: 0,
            patch: 0,
        })));
    }
    let isa = isa(target, batch.settings.pic, &batch.settings.opt_level)?;
    let mut module = ObjectModule::new(
        ObjectBuilder::new(isa, "fai", default_libcall_names()).map_err(Fault::new)?,
    );
    let symbols = declarations(&mut module, batch, false, &mut None)?;
    for f in &batch.functions {
        let name = f.signature.name.as_str();
        let mut context =
            function(&mut module, &symbols, f, !batch.settings.pic, inspection.as_deref_mut())
                .map_err(|e| e.at(name))?;
        module
            .define_function(symbols.functions[name], &mut context)
            .map_err(|e| Fault::new(e).at(name))?;
    }
    module.finish().emit().map_err(Fault::new)
}

#[cfg(test)]
mod tests {
    use object::{Object, ObjectSection};
    use serde_json::json;

    use super::*;

    // The compiler returns a Result tag and up to seven owned words.
    // Force both the return and a caller's use of the final register.
    #[track_caller]
    fn wide_results(target: &str, count: usize, expected: object::BinaryFormat) {
        let input = json!({
            "version":1, "target":target,
            "settings":{"optLevel":"speed","pic":!target.ends_with("-msvc")},
            "imports":[], "dataImports":[], "data":[],
            "functions":[
                {"signature":{"name":"produce","params":["i64"],"returns":vec!["i64";count]},
                 "export":true,"slots":[],
                 "blocks":[{"params":["i64"],"ops":[],"exit":{"return":vec![0;count]}}]},
                {"signature":{"name":"consume","params":["i64"],"returns":["i64"]},
                 "export":true,"slots":[],
                 "blocks":[{"params":["i64"],"ops":[{"call":["produce",[0]]}],
                            "exit":{"return":[count]}}]}
            ]
        });
        let batch: Batch = serde_json::from_value(input).unwrap();
        let object = object_for(target.parse().unwrap(), &batch, None).unwrap();
        let file = object::File::parse(object.as_slice()).unwrap();
        assert_eq!(file.architecture(), object::Architecture::Aarch64);
        assert_eq!(file.format(), expected);
    }

    #[test]
    fn arm64_elf_direct_call_returns_seven_words() {
        wide_results("aarch64-unknown-linux-gnu", 7, object::BinaryFormat::Elf);
    }

    #[test]
    fn arm64_coff_direct_call_returns_eight_words() {
        wide_results("aarch64-pc-windows-msvc", 8, object::BinaryFormat::Coff);
    }

    #[test]
    fn arm64_macho_direct_call_returns_eight_words() {
        wide_results("aarch64-apple-darwin", 8, object::BinaryFormat::MachO);
    }

    // Inspect the real object writer on all test hosts without permitting
    // cross-target requests at the public process boundary.
    fn addresses(target: &str, pic: bool) -> Vec<u8> {
        let expected = json!({
            "version":1, "target":target, "settings":{"optLevel":"speed", "pic":pic},
            "imports":[], "dataImports":["external"],
            "data":[{"name":"cell","export":false,"writable":false,"align":8,
                     "bytes":[0,0,0,0,0,0,0,0],"relocations":[]}],
            "functions":[
                {"signature":{"name":"local","params":[],"returns":["i64"]},
                 "export":false,"slots":[],
                 "blocks":[{"params":[],"ops":[{"const":["i64",7]}],"exit":{"return":[0]}}]},
                {"signature":{"name":"entry","params":[],"returns":["i64"]},
                 "export":true,"slots":[], "blocks":[{"params":[],
                    "ops":[{"address":"cell"},{"address":"external"},{"address":"local"},
                           {"call":["local",[]]},{"bin":["add",0,1]},{"bin":["add",2,3]},
                           {"bin":["add",4,5]}],
                    "exit":{"return":[6]}}]}
            ]
        });
        let input = if let Some(path) = std::env::var_os("FAI_TEST_COFF_REQUEST").filter(|_| !pic) {
            // Only accept the exact fixed program. Cross-target emission is
            // confined to this test binary, outside the native adapter CLI.
            let supplied: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(supplied, expected);
            supplied
        } else {
            expected
        };
        let batch: Batch = serde_json::from_value(input).unwrap();
        object_for(target.parse().unwrap(), &batch, None).unwrap()
    }

    #[test]
    fn arm64_coff_uses_absolute_local_and_imported_symbol_slots() {
        let bytes = addresses("aarch64-pc-windows-msvc", false);
        let file = object::File::parse(bytes.as_slice()).unwrap();
        assert_eq!(file.format(), object::BinaryFormat::Coff);
        assert_eq!(file.architecture(), object::Architecture::Aarch64);
        let slots = file
            .sections()
            .flat_map(|section| section.relocations())
            .filter(|(_, reloc)| {
                reloc.kind() == object::RelocationKind::Absolute && reloc.size() == 64
            })
            .count();
        assert!(slots >= 3, "only {slots} absolute symbol slots");
        if std::env::var_os("FAI_TEST_COFF_REQUEST").is_some() {
            println!("FAI_TEST_COFF_OBJECT:{}", json!(bytes));
        }
    }

    #[test]
    fn darwin_objects_record_the_macos_platform() {
        let bytes = addresses("aarch64-apple-darwin", true);
        let file =
            object::read::macho::MachOFile64::<object::LittleEndian>::parse(bytes.as_slice())
                .unwrap();
        let version = file
            .macho_load_commands()
            .unwrap()
            .find_map(|cmd| cmd.unwrap().build_version().unwrap())
            .unwrap();
        assert_eq!(version.platform.get(file.endian()), object::macho::PLATFORM_MACOS);
        assert_eq!(version.minos.get(file.endian()), 11 << 16);
    }
}
