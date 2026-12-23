//! Retain one linked suite's declarations and *unrelocated* definitions.
//! The next child allocates its own module and resolves every symbol again.
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use cranelift_codegen::{binemit::Reloc, ir::Signature};
use cranelift_jit::JITModule;
use cranelift_module::{
    DataDescription, DataId, FuncId, FuncOrDataId, Linkage, Module, ModuleReloc, ModuleRelocTarget,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::emit::rebind::fits;
use crate::{cache, emit, runtime};

const LIMIT: usize = 16 << 20;
const TAG: &[u8] = b"fai-complete-worker-v1\0";

pub(super) struct Ticket {
    key: [u8; 32],
    path: PathBuf,
}

impl Ticket {
    pub(super) fn new(image: &str, storage: &Path) -> Option<Self> {
        let mut digest = Sha256::new();
        digest.update(TAG);
        digest.update(cache::identity()?);
        digest.update(image.as_bytes());
        Some(Self { key: digest.finalize().into(), path: storage.with_file_name("jit-image.bin") })
    }

    pub(super) fn load(&self) -> Option<(JITModule, i64, i64)> {
        let info = fs::symlink_metadata(&self.path).ok()?;
        if !info.is_file() || info.len() > LIMIT as u64 {
            return None;
        }
        let mut file = fs::File::open(&self.path).ok()?.take((LIMIT + 1) as u64);
        let mut key = [0; 32];
        file.read_exact(&mut key).ok()?;
        if key != self.key {
            return None;
        }
        let mut bytes = Vec::with_capacity(info.len() as usize);
        bytes.extend_from_slice(&key);
        file.read_to_end(&mut bytes).ok()?;
        let (data, checksum) = bytes.split_at_checked(bytes.len().checked_sub(32)?)?;
        if bytes.len() > LIMIT || &Sha256::digest(data)[..] != checksum {
            return None;
        }
        let (table, body) = postcard::take_from_bytes::<Table>(data.get(32..)?).ok()?;
        table.restore(body)
    }

    pub(super) fn publish(
        &self,
        module: &JITModule,
        recorder: Recorder,
        request: &super::Request,
    ) -> Option<()> {
        if recorder.invalid {
            return None;
        }
        let declarations = module.declarations();
        let table = Table {
            level: request.units[0].settings.opt_level.clone(),
            entry: request.entry.clone(),
            builder: request.builder.clone(),
            functions: declarations
                .get_functions()
                .map(|(_, f)| (f.name.clone(), f.linkage.is_definable(), f.signature.clone()))
                .collect(),
            data: declarations
                .get_data_objects()
                .map(|(_, d)| (d.name.clone(), d.linkage.is_definable(), d.writable))
                .collect(),
            definitions: recorder.definitions,
        };
        let header = postcard::to_allocvec(&table).ok()?;
        if header.len() + recorder.contents.len() + 64 > LIMIT {
            return None;
        }
        let mut out = tempfile::NamedTempFile::new_in(self.path.parent()?).ok()?;
        let mut hash = Sha256::new();
        for part in [&self.key[..], &header, &recorder.contents] {
            hash.update(part);
            out.write_all(part).ok()?;
        }
        out.write_all(&hash.finalize()).ok()?;
        out.persist(&self.path).ok()?;
        Some(())
    }
}

#[derive(Serialize, Deserialize)]
enum Symbol {
    Function(u32),
    Data(u32),
    Offset(u32),
}

#[derive(Serialize, Deserialize)]
struct Definition {
    id: Symbol,
    align: u64,
    size: u32,
    links: Vec<(u32, Reloc, Symbol, i64)>,
}

#[derive(Default)]
pub(super) struct Recorder {
    invalid: bool,
    definitions: Vec<Definition>,
    contents: Vec<u8>,
}

impl emit::Recorder for Recorder {
    fn record(&mut self, id: FuncOrDataId, align: u64, bytes: &[u8], links: &[ModuleReloc]) {
        if self.invalid {
            return;
        }
        self.invalid = true;
        if self.contents.len() + bytes.len() > LIMIT || self.definitions.len() >= 65_536 {
            return;
        }
        let mut fixups = Vec::with_capacity(links.len());
        for link in links {
            if !fits(link.kind, link.offset, bytes.len()) {
                return;
            }
            let symbol = match link.name {
                ModuleRelocTarget::User { namespace: 0, index } => Symbol::Function(index),
                ModuleRelocTarget::User { namespace: 1, index } => Symbol::Data(index),
                ModuleRelocTarget::FunctionOffset(f, offset) if id == FuncOrDataId::Func(f) => {
                    Symbol::Offset(offset)
                }
                _ => return,
            };
            fixups.push((link.offset, link.kind, symbol, link.addend));
        }
        let id = match id {
            FuncOrDataId::Func(f) => Symbol::Function(f.as_u32()),
            FuncOrDataId::Data(d) => Symbol::Data(d.as_u32()),
        };
        self.definitions.push(Definition { id, align, size: bytes.len() as u32, links: fixups });
        self.contents.extend_from_slice(bytes);
        self.invalid = false;
    }
}

#[derive(Serialize, Deserialize)]
struct Table {
    level: String,
    entry: String,
    builder: String,
    functions: Vec<(Option<String>, bool, Signature)>,
    data: Vec<(Option<String>, bool, bool)>,
    definitions: Vec<Definition>,
}

fn linkage(defined: bool) -> Linkage {
    if defined { Linkage::Export } else { Linkage::Import }
}

fn define_data(
    module: &mut JITModule,
    id: DataId,
    align: u64,
    bytes: &[u8],
    links: Vec<ModuleReloc>,
) -> Option<()> {
    let mut desc = DataDescription::new();
    desc.define(bytes.into());
    desc.set_align(align);
    for link in links {
        if link.kind != Reloc::Abs8 || link.addend != 0 || link.offset % 8 != 0 {
            return None;
        }
        match link.name {
            ModuleRelocTarget::User { namespace: 0, .. } => {
                let reference = desc.import_function(link.name);
                desc.write_function_addr(link.offset, reference);
            }
            ModuleRelocTarget::User { namespace: 1, .. } => {
                let reference = desc.import_global_value(link.name);
                desc.write_data_addr(link.offset, reference, 0);
            }
            _ => return None,
        }
    }
    module.define_data(id, &desc).ok()
}

impl Table {
    fn restore(self, mut contents: &[u8]) -> Option<(JITModule, i64, i64)> {
        let exported = |name: &str| {
            self.data.iter().any(|(symbol, defined, writable)| {
                *defined && !writable && symbol.as_deref() == Some(name)
            })
        };
        if self.entry == self.builder || !exported(&self.entry) || !exported(&self.builder) {
            return None;
        }
        let functions = runtime::functions();
        let data = runtime::data();
        for (symbol, defined, _) in &self.functions {
            if !defined && !functions.contains_key(symbol.as_deref()?) {
                return None;
            }
        }
        for (symbol, defined, _) in &self.data {
            if !defined && !data.contains_key(symbol.as_deref()?) {
                return None;
            }
        }
        let mut module = JITModule::new(super::builder(&self.level, functions, data).ok()?);
        // Local ordinals in this file only have meaning if both namespaces
        // are rebuilt in order. Each local definition must be supplied once.
        let mut code = Vec::with_capacity(self.functions.len());
        let mut cells = Vec::with_capacity(self.data.len());
        for (symbol, defined, sig) in self.functions {
            let id = match symbol {
                Some(name) => module.declare_function(&name, linkage(defined), &sig).ok()?,
                None if defined => module.declare_anonymous_function(&sig).ok()?,
                _ => return None,
            };
            if id.as_u32() as usize != code.len() {
                return None;
            }
            code.push(defined);
        }
        for (symbol, defined, writable) in self.data {
            let id = match symbol {
                Some(name) => module.declare_data(&name, linkage(defined), writable, false).ok()?,
                None if defined => module.declare_anonymous_data(writable, false).ok()?,
                _ => return None,
            };
            if id.as_u32() as usize != cells.len() {
                return None;
            }
            cells.push(defined);
        }
        for part in self.definitions {
            let (bytes, rest) = contents.split_at_checked(part.size as usize)?;
            contents = rest;
            if bytes.is_empty() || !part.align.is_power_of_two() || part.align > 4096 {
                return None;
            }
            let mut links = Vec::with_capacity(part.links.len());
            for (offset, kind, symbol, addend) in part.links {
                if !fits(kind, offset, bytes.len()) {
                    return None;
                }
                let name = match symbol {
                    Symbol::Function(i) if (i as usize) < code.len() => FuncId::from_u32(i).into(),
                    Symbol::Data(i) if (i as usize) < cells.len() => DataId::from_u32(i).into(),
                    Symbol::Offset(n) if n < part.size => {
                        let Symbol::Function(i) = part.id else { return None };
                        code.get(i as usize)?;
                        ModuleRelocTarget::FunctionOffset(FuncId::from_u32(i), n)
                    }
                    _ => return None,
                };
                links.push(ModuleReloc { offset, kind, name, addend });
            }
            match part.id {
                Symbol::Function(index) => {
                    if !std::mem::take(code.get_mut(index as usize)?) {
                        return None;
                    }
                    module
                        .define_function_bytes(FuncId::from_u32(index), part.align, bytes, &links)
                        .ok()?;
                }
                Symbol::Data(index) => {
                    if !std::mem::take(cells.get_mut(index as usize)?) {
                        return None;
                    }
                    define_data(&mut module, DataId::from_u32(index), part.align, bytes, links)?;
                }
                Symbol::Offset(_) => return None,
            }
        }
        if !contents.is_empty() || code.contains(&true) || cells.contains(&true) {
            return None;
        }
        module.finalize_definitions().ok()?;
        let entry = super::address(&module, &self.entry).ok()?;
        let builder = super::address(&module, &self.builder).ok()?;
        Some((module, entry, builder))
    }
}
