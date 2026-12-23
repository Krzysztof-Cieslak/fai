//! Rebind verified worker code to the current module. A symbol's position in
//! its own batch is stable across workspaces; a Cranelift module ID is not.

use std::sync::Arc;

use cranelift_codegen::binemit::Reloc;
use cranelift_module::{DataId, FuncId, Module, ModuleReloc, ModuleRelocTarget};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::Symbols;
use crate::cache::{Cache, MAX_ENTRY};
use crate::ir::Batch;

type Key = [u8; 32];

/// If the worker cannot identify itself, keep the Cranelift stencil path.
pub(super) fn identity() -> Option<Key> {
    let mut file = std::fs::File::open(std::env::current_exe().ok()?).ok()?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest).ok()?;
    Some(digest.finalize().into())
}

pub(super) struct BatchKeys {
    base: Key,
    functions: Vec<FuncId>,
    data: Vec<DataId>,
}

impl BatchKeys {
    pub(super) fn new(
        module: &impl Module,
        identity: Key,
        symbols: &Symbols<'_>,
        batch: &Batch,
    ) -> Option<Arc<Self>> {
        // Include declarations from preceding units insofar as they affect
        // code generation: a resolved import may now be a colocated symbol.
        let mut hash = Sha256::new();
        hash.update(b"fai-worker-code-v1\0");
        hash.update(identity);
        let declarations = module.declarations();
        let functions: Vec<_> = symbols.functions.values().copied().collect();
        let data: Vec<_> = symbols.data.values().copied().collect();
        for id in &functions {
            hash.update([u8::from(declarations.get_function_decl(*id).linkage.is_final())]);
        }
        for id in &data {
            hash.update([u8::from(declarations.get_data_decl(*id).linkage.is_final())]);
        }
        hash.update(serde_json::to_vec(batch).ok()?);
        Some(Arc::new(Self { base: hash.finalize().into(), functions, data }))
    }

    pub(super) fn at(self: &Arc<Self>, index: usize) -> Slot {
        let mut hash = Sha256::new();
        hash.update(self.base);
        hash.update(index.to_le_bytes());
        Slot { key: hash.finalize().into(), batch: self.clone() }
    }

    fn target(&self, name: &ModuleRelocTarget, current: FuncId) -> Option<Target> {
        match *name {
            ModuleRelocTarget::User { namespace: 0, index } => {
                self.functions.iter().position(|id| id.as_u32() == index).map(Target::Function)
            }
            ModuleRelocTarget::User { namespace: 1, index } => {
                self.data.iter().position(|id| id.as_u32() == index).map(Target::Data)
            }
            ModuleRelocTarget::FunctionOffset(id, offset) if id == current => {
                Some(Target::Offset(offset))
            }
            _ => None,
        }
    }
}

pub(super) struct Slot {
    key: Key,
    batch: Arc<BatchKeys>,
}

#[derive(Deserialize, Serialize)]
enum Target {
    Function(usize),
    Data(usize),
    Offset(u32),
}

#[derive(Deserialize, Serialize)]
struct Link(u32, Reloc, Target, i64);

pub(super) struct Code {
    pub(super) bytes: Vec<u8>,
    pub(super) alignment: u64,
    pub(super) relocations: Vec<ModuleReloc>,
}

// Unsupported relocation forms retain the ordinary stencil path. Check
// the complete patch range on both sides of the cache boundary.
fn fits(kind: Reloc, offset: u32, length: usize) -> bool {
    let width = match kind {
        Reloc::Abs8 => 8,
        Reloc::X86PCRel4 | Reloc::X86CallPCRel4 if cfg!(target_arch = "x86_64") => 4,
        Reloc::Arm64Call | Reloc::Aarch64AdrPrelPgHi21 | Reloc::Aarch64AddAbsLo12Nc
            if cfg!(target_arch = "aarch64") && offset.is_multiple_of(4) =>
        {
            4
        }
        _ => return false,
    };
    (offset as usize).checked_add(width).is_some_and(|end| end <= length)
}

impl Slot {
    pub(super) fn save(
        &self,
        cache: &mut Cache,
        current: FuncId,
        bytes: &[u8],
        alignment: u64,
        relocations: &[ModuleReloc],
    ) -> Option<()> {
        if bytes.is_empty() || bytes.len() > MAX_ENTRY || relocations.len() > 8192 {
            return None;
        }
        let mut links = Vec::with_capacity(relocations.len());
        for r in relocations {
            if !fits(r.kind, r.offset, bytes.len()) {
                return None;
            }
            let target = self.batch.target(&r.name, current)?;
            links.push(Link(r.offset, r.kind, target, r.addend));
        }
        let mut payload = serde_json::to_vec(&(alignment, links)).ok()?;
        let size = u32::try_from(payload.len()).ok()?;
        payload.extend_from_slice(bytes);
        payload.extend_from_slice(&size.to_le_bytes());
        cache.save_native(self.key, payload);
        Some(())
    }

    pub(super) fn load(&self, cache: &Cache, current: FuncId) -> Option<Code> {
        let bytes = cache.native(&self.key)?;
        let (payload, trailer) = bytes.split_at_checked(bytes.len().checked_sub(4)?)?;
        let header = u32::from_le_bytes(trailer.try_into().ok()?) as usize;
        let (links, code) = payload.split_at_checked(header)?;
        let (alignment, links): (u64, Vec<Link>) = serde_json::from_slice(links).ok()?;
        if code.is_empty() || !alignment.is_power_of_two() || alignment > 4096 || links.len() > 8192
        {
            return None;
        }
        let mut relocations = Vec::with_capacity(links.len());
        for Link(offset, kind, target, addend) in links {
            if !fits(kind, offset, code.len()) {
                return None;
            }
            let name = match target {
                Target::Function(i) => (*self.batch.functions.get(i)?).into(),
                Target::Data(i) => (*self.batch.data.get(i)?).into(),
                Target::Offset(i) if (i as usize) < code.len() => {
                    ModuleRelocTarget::FunctionOffset(current, i)
                }
                Target::Offset(_) => return None,
            };
            relocations.push(ModuleReloc { offset, kind, name, addend });
        }
        Some(Code { bytes: code.to_vec(), alignment, relocations })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cranelift_jit::{JITBuilder, JITModule};
    use cranelift_module::default_libcall_names;
    use serde_json::json;

    fn slots(a: u32, b: u32) -> Arc<BatchKeys> {
        Arc::new(BatchKeys {
            base: [1; 32],
            functions: vec![FuncId::from_u32(a)],
            data: vec![DataId::from_u32(b)],
        })
    }

    fn reference(name: ModuleRelocTarget, offset: u32) -> ModuleReloc {
        ModuleReloc { name, offset, addend: -4, kind: Reloc::Abs8 }
    }

    #[test]
    fn later_workers_assign_their_own_function_and_data_ids() {
        let source = slots(17, 22);
        let mut cache = Cache::default();
        let old = FuncId::from_u32(9);
        let links = [
            reference(source.functions[0].into(), 0),
            reference(source.data[0].into(), 8),
            reference(ModuleRelocTarget::FunctionOffset(old, 3), 16),
        ];
        source.at(1).save(&mut cache, old, &[7; 24], 64, &links).unwrap();
        let destination = slots(5, 8);
        let new = FuncId::from_u32(2);
        let code = destination.at(1).load(&cache, new).unwrap();
        assert_eq!(code.alignment, 64);
        assert_eq!(code.bytes, [7; 24]);
        let [first, second, third] = &code.relocations[..] else { panic!("lost relocation") };
        assert_eq!(FuncId::from_name(&first.name), destination.functions[0]);
        assert_eq!(DataId::from_name(&second.name), destination.data[0]);
        assert!(matches!(third.name, ModuleRelocTarget::FunctionOffset(id, 3) if id == new));
        assert_eq!((second.kind, second.offset, second.addend), (Reloc::Abs8, 8, -4));
    }

    #[test]
    fn different_functions_in_a_unit_have_distinct_keys() {
        let group = slots(5, 4);
        assert_ne!(group.at(0).key, group.at(1).key);
    }

    #[test]
    fn an_unmapped_reference_falls_back_to_the_stencil() {
        let entry = slots(3, 4).at(0);
        let mut cache = Cache::default();
        let id = FuncId::from_u32(0);
        assert!(entry.save(&mut cache, id, &[1; 8], 64, &[reference(id.into(), 0)]).is_none());
        assert!(entry.load(&cache, id).is_none());
    }

    fn rejected(alignment: u64, links: Vec<Link>) -> bool {
        let entry = slots(3, 4).at(0);
        let mut payload = serde_json::to_vec(&(alignment, links)).unwrap();
        let length = payload.len() as u32;
        payload.extend_from_slice(&[0; 8]);
        payload.extend_from_slice(&length.to_le_bytes());
        let mut cache = Cache::default();
        cache.save_native(entry.key, payload);
        entry.load(&cache, FuncId::from_u32(42)).is_none()
    }

    #[test]
    fn a_patch_may_not_overwrite_the_end_of_the_function() {
        assert!(rejected(64, vec![Link(1, Reloc::Abs8, Target::Data(0), 0)]));
    }

    #[test]
    fn out_of_range_function_slots_are_cache_misses() {
        assert!(rejected(64, vec![Link(0, Reloc::Abs8, Target::Function(1), 0)]));
    }

    #[test]
    fn offsets_into_another_function_are_not_local() {
        assert!(rejected(64, vec![Link(0, Reloc::Abs8, Target::Offset(8), 0)]));
    }

    #[test]
    fn invalid_alignment_is_a_cache_miss() {
        assert!(rejected(12, Vec::new()));
    }

    #[test]
    fn truncated_unit_header_is_a_cache_miss() {
        let entry = slots(3, 4).at(0);
        let mut cache = Cache::default();
        cache.save_native(entry.key, vec![255; 4]);
        assert!(entry.load(&cache, FuncId::from_u32(4)).is_none());
    }

    fn key(identity: u8, n: i64, resolved: bool) -> Key {
        let target = target_lexicon::HOST;
        let isa = super::super::isa(target.clone(), false, "speed").unwrap();
        let mut module = JITModule::new(JITBuilder::with_isa(isa, default_libcall_names()));
        if resolved {
            module.declare_data("cell", cranelift_module::Linkage::Export, false, false).unwrap();
        }
        let batch: Batch = serde_json::from_value(json!({
            "version":1, "target":target.to_string(), "settings":{"optLevel":"speed","pic":false},
            "imports":[], "dataImports":["cell"],"data":[],
            "functions":[{"signature":{"name":"entry","params":[],"returns":["i64"]},
                          "export":true, "slots":[], "blocks":[{"params":[],
                            "ops":[{"const":["i64",n]}],"exit":{"return":[0]}}]}]
        }))
        .unwrap();
        let symbols = super::super::declarations(&mut module, &batch, true).unwrap();
        BatchKeys::new(&module, [identity; 32], &symbols, &batch).unwrap().at(0).key
    }

    #[test]
    fn the_worker_binary_participates_in_each_key() {
        assert_ne!(key(1, 42, false), key(2, 42, false));
    }

    #[test]
    fn a_new_literal_cannot_use_the_previous_code() {
        assert_ne!(key(1, 42, false), key(1, -42, false));
    }

    #[test]
    fn changing_import_colocation_changes_the_key() {
        assert_ne!(key(1, 42, false), key(1, 42, true));
    }
}
