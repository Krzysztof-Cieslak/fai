//! Validate every reference, block edge, value type and relocation before emission.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{
    Batch, Binary, Edge, Exit, Fault, Function, Op, Result, Signature, Ty, VERSION, native_target,
};

type Symbols<'a> = BTreeMap<&'a str, Option<&'a Signature>>;

fn signature(params: &[Ty], returns: &[Ty], tail: bool) -> Result<()> {
    if params.len() > 256 {
        return Err(Fault::new("signature exceeds the supported argument limit"));
    }
    let win64 = cfg!(all(target_arch = "x86_64", target_os = "windows"));
    if tail {
        // Private entries return either floating components or one tag
        // and owned words. The host ABI covers up to two integer results
        // except on Windows x64, which needs the private convention for two.
        let words = (if win64 { 2..=8 } else { 3..=8 }).contains(&returns.len())
            && returns.iter().all(|ty| *ty == Ty::I64);
        let floats = (1..=8).contains(&returns.len()) && returns.iter().all(|ty| *ty == Ty::F64);
        if !words && !floats {
            return Err(Fault::new(
                "private return convention requires up to eight f64 components or a wide group of up to eight i64 words",
            ));
        }
    } else if returns.len() > if win64 { 1 } else { 2 } {
        return Err(Fault::new("signature exceeds the supported host register limit"));
    }
    Ok(())
}

fn declare<'a>(symbols: &mut Symbols<'a>, name: &'a str, sig: Option<&'a Signature>) -> Result<()> {
    if name.is_empty()
        || name.len() > 4096
        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err(Fault::new("invalid native symbol").at(name));
    }
    if symbols.insert(name, sig).is_some() {
        return Err(Fault::new("duplicate native symbol").at(name));
    }
    if let Some(sig) = sig {
        signature(&sig.params, &sig.returns, sig.tail).map_err(|e| e.at(name))?;
    }
    Ok(())
}

fn value(values: &[Ty], index: usize) -> Result<Ty> {
    values.get(index).copied().ok_or_else(|| Fault::new(format!("undefined value {index}")))
}

fn expect(values: &[Ty], index: usize, ty: Ty) -> Result<()> {
    let actual = value(values, index)?;
    if actual != ty {
        return Err(Fault::new(format!("value {index} has type {actual:?}, expected {ty:?}")));
    }
    Ok(())
}

fn args(values: &[Ty], indices: &[usize], expected: &[Ty]) -> Result<()> {
    if indices.len() != expected.len() {
        return Err(Fault::new(format!(
            "expected {} arguments, got {}",
            expected.len(),
            indices.len()
        )));
    }
    for (&index, &ty) in indices.iter().zip(expected) {
        expect(values, index, ty)?;
    }
    Ok(())
}

fn operation(op: &Op, values: &mut Vec<Ty>, symbols: &Symbols<'_>, slots: &[u32]) -> Result<()> {
    match op {
        Op::Cold => {}
        Op::Const(ty, payload) => {
            if (*ty == Ty::I8 && i8::try_from(*payload).is_err())
                || (*ty == Ty::I16 && i16::try_from(*payload).is_err())
                || (*ty == Ty::I32 && i32::try_from(*payload).is_err())
            {
                return Err(Fault::new("integer constant is out of range"));
            }
            values.push(*ty);
        }
        Op::Bin(kind, a, b) => {
            let ty = value(values, *a)?;
            expect(values, *b, ty)?;
            if ty == Ty::F64
                && !matches!(kind, Binary::Add | Binary::Sub | Binary::Mul | Binary::Div)
            {
                return Err(Fault::new("unsupported floating-point operation"));
            }
            values.push(match kind {
                Binary::Eq
                | Binary::Ne
                | Binary::Lt
                | Binary::Le
                | Binary::Gt
                | Binary::Ge
                | Binary::Ult => Ty::I8,
                _ => ty,
            });
        }
        Op::Imm(kind, id, literal) => {
            use crate::ir::Immediate as Imm;

            expect(values, *id, Ty::I64)?;
            if matches!(kind, Imm::Shl | Imm::Shr | Imm::Ushr) && !(0..64).contains(literal) {
                return Err(Fault::new("shift amount is outside the word"));
            }
            values.push(match kind {
                Imm::Eq | Imm::Ne | Imm::Lt | Imm::Le | Imm::Gt | Imm::Ge => Ty::I8,
                _ => Ty::I64,
            });
        }
        Op::Select(flag, yes, no) => {
            expect(values, *flag, Ty::I8)?;
            expect(values, *yes, Ty::I64)?;
            expect(values, *no, Ty::I64)?;
            values.push(Ty::I64);
        }
        Op::AddOverflow(left, right) | Op::SubOverflow(left, right) => {
            expect(values, *left, Ty::I64)?;
            expect(values, *right, Ty::I64)?;
            values.extend([Ty::I64, Ty::I8]);
        }
        Op::SignedToFloat(id) => {
            expect(values, *id, Ty::I64)?;
            values.push(Ty::F64);
        }
        Op::TruncateSigned(id) => {
            expect(values, *id, Ty::F64)?;
            values.push(Ty::I64);
        }
        Op::SquareRoot(id) => {
            expect(values, *id, Ty::F64)?;
            values.push(Ty::F64);
        }
        Op::ExtendByte(id) => {
            expect(values, *id, Ty::I8)?;
            values.push(Ty::I64);
        }
        Op::Load(ty, address, _) => {
            expect(values, *address, Ty::I64)?;
            values.push(*ty);
        }
        Op::AtomicLoad(address) | Op::Readonly(address, _) | Op::LoadByte(address, _) => {
            expect(values, *address, Ty::I64)?;
            values.push(Ty::I64);
        }
        Op::Store(source, address, _) | Op::StoreInBounds(source, address, _) => {
            value(values, *source)?;
            expect(values, *address, Ty::I64)?;
        }
        Op::StackStore(source, slot, offset) => {
            if !matches!(value(values, *source)?, Ty::I64 | Ty::F64) {
                return Err(Fault::new("stack store needs a full word"));
            }
            let size = *slots.get(*slot).ok_or_else(|| Fault::new("undefined stack slot"))?;
            let end = u32::try_from(*offset).ok().and_then(|n| n.checked_add(8));
            if offset % 8 != 0 || end.is_none_or(|n| n > size) {
                return Err(Fault::new("stack store outside aligned slot range"));
            }
        }
        Op::Stack(slot) => {
            if *slot >= slots.len() {
                return Err(Fault::new("undefined stack slot"));
            }
            values.push(Ty::I64);
        }
        Op::Address(name) => {
            if !symbols.contains_key(name.as_str()) {
                return Err(Fault::new(format!("undefined symbol {name}")));
            }
            values.push(Ty::I64);
        }
        Op::Call(name, indices) => {
            let sig = symbols
                .get(name.as_str())
                .copied()
                .flatten()
                .ok_or_else(|| Fault::new(format!("undefined function {name}")))?;
            args(values, indices, &sig.params)?;
            values.extend(&sig.returns);
        }
        Op::Indirect(pointer, params, returns, indices) => {
            signature(params, returns, false)?;
            expect(values, *pointer, Ty::I64)?;
            args(values, indices, params)?;
            values.extend(returns);
        }
        Op::Bitcast(ty, id) => {
            if !matches!((ty, value(values, *id)?), (Ty::I64, Ty::F64) | (Ty::F64, Ty::I64)) {
                return Err(Fault::new("bitcast must convert between i64 and f64"));
            }
            values.push(*ty);
        }
    }
    Ok(())
}

fn edge(function: &Function, values: &[Ty], (target, indices): &Edge) -> Result<()> {
    if *target == 0 {
        return Err(Fault::new("branch into entry block"));
    }
    let block = function.blocks.get(*target).ok_or_else(|| Fault::new("undefined block"))?;
    args(values, indices, &block.params)
}

fn exit(function: &Function, values: &[Ty], end: &Exit) -> Result<()> {
    match end {
        Exit::Jump(to) => edge(function, values, to),
        Exit::Branch(test, yes, no) => {
            expect(values, *test, Ty::I8)?;
            edge(function, values, yes)?;
            edge(function, values, no)
        }
        Exit::Return(indices) => args(values, indices, &function.signature.returns),
        Exit::Trap => Ok(()),
    }
}

fn function(f: &Function, symbols: &Symbols<'_>) -> Result<()> {
    let Some(entry) = f.blocks.first() else {
        return Err(Fault::new("missing entry block"));
    };
    if entry.params != f.signature.params {
        return Err(Fault::new("entry parameters do not match signature"));
    }
    if f.slots.contains(&0)
        || f.slots.iter().map(|&n| u64::from(n).next_multiple_of(8)).sum::<u64>() > 1 << 20
    {
        return Err(Fault::new("invalid stack layout"));
    }
    for (index, block) in f.blocks.iter().enumerate() {
        if block.params.len() > 4096 {
            return Err(Fault::new("too many block parameters").in_block(index, 0));
        }
        let mut values = block.params.clone();
        for (position, op) in block.ops.iter().enumerate() {
            if matches!(op, Op::Cold) && (position != 0 || index == 0) {
                return Err(Fault::new("cold marker must start a non-entry block")
                    .in_block(index, position));
            }
            operation(op, &mut values, symbols, &f.slots)
                .map_err(|e| e.in_block(index, position))?;
        }
        exit(f, &values, &block.exit).map_err(|e| e.in_block(index, block.ops.len()))?;
    }
    let mut seen = vec![false; f.blocks.len()];
    let mut work = vec![0];
    while let Some(index) = work.pop() {
        if std::mem::replace(&mut seen[index], true) {
            continue;
        }
        match &f.blocks[index].exit {
            Exit::Jump(to) => work.push(to.0),
            Exit::Branch(_, yes, no) => work.extend([yes.0, no.0]),
            Exit::Return(_) | Exit::Trap => {}
        }
    }
    if let Some(index) = seen.iter().position(|reached| !reached) {
        return Err(Fault::new("unreachable block").in_block(index, 0));
    }
    Ok(())
}

pub(crate) fn check(batch: &Batch) -> Result<Vec<&str>> {
    check_mode(batch, batch.target != "aarch64-pc-windows-msvc")
}

pub(crate) fn check_mode(batch: &Batch, pic: bool) -> Result<Vec<&str>> {
    if batch.version != VERSION || !native_target(&batch.target) {
        return Err(Fault::new("unsupported adapter version or target"));
    }
    if batch.settings.pic != pic || !matches!(batch.settings.opt_level.as_str(), "speed" | "none") {
        return Err(Fault::new("unsupported code generation settings"));
    }
    if batch.functions.is_empty() && batch.data.is_empty() {
        return Err(Fault::new("empty object"));
    }
    let mut symbols = Symbols::new();
    for sig in batch.imports.iter().chain(batch.functions.iter().map(|f| &f.signature)) {
        declare(&mut symbols, &sig.name, Some(sig))?;
    }
    for name in batch.data_imports.iter().chain(batch.data.iter().map(|d| &d.name)) {
        declare(&mut symbols, name, None)?;
    }
    for data in &batch.data {
        if !data.align.is_power_of_two() || data.align > 4096 || data.bytes.is_empty() {
            return Err(Fault::new("invalid data size or alignment").at(&data.name));
        }
        let mut slots = BTreeSet::new();
        for (offset, target) in &data.relocations {
            if offset % 8 != 0
                || u64::from(*offset) + 8 > data.bytes.len() as u64
                || !slots.insert(*offset)
                || !symbols.contains_key(target.as_str())
            {
                return Err(Fault::new("invalid data relocation").at(&data.name));
            }
        }
    }
    for f in &batch.functions {
        function(f, &symbols).map_err(|e| e.at(&f.signature.name))?;
    }
    Ok(batch
        .functions
        .iter()
        .filter(|f| f.export)
        .map(|f| f.signature.name.as_str())
        .chain(batch.data.iter().filter(|d| d.export).map(|d| d.name.as_str()))
        .collect())
}
