//! Bounded Cranelift compilation cache for workers in one private session.
//!
//! Only the parent compiler opts in, using its own fresh work directory.
//! The file contains relocatable stencils and code with symbolic references.
//! It retains no process addresses, argument vectors, library handles or
//! execution results. Treat the work directory as trusted compiler storage,
//! like the native object cache.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::OnceLock;

use cranelift_codegen::incremental_cache::CacheKvStore;
use sha2::{Digest, Sha256};

use crate::ir::{Batch, Fault, Result};

const MAGIC: &[u8] = b"FAIJIT02";
const MAX_FILE: usize = 32 << 20;
pub(crate) const MAX_ENTRY: usize = 2 << 20;
const MAX_KEYS: usize = 65_536;
const CHECKSUM: usize = 32;
const PREFIX: usize = 32 + 4;
type Key = [u8; 32];

/// A matching declaration can still need the original body if a relocation
/// changes or machine code was evicted partway through a link.
pub(crate) struct Unit<'a> {
    pub(crate) key: Key,
    pub(crate) restored: bool,
    source: &'a [u8],
}

impl<'a> Unit<'a> {
    pub(crate) fn new(adapter: Key, source: &'a [u8]) -> Self {
        let mut digest = Sha256::new();
        digest.update(b"fai-verified-unit-v1\0");
        digest.update(adapter);
        digest.update(source);
        Self { key: digest.finalize().into(), restored: false, source }
    }

    pub(crate) fn original(&self) -> Result<Batch> {
        serde_json::from_slice(self.source).map_err(Fault::new)
    }

    pub(crate) fn decode(&mut self, cache: &Cache) -> Result<Batch> {
        if let Some(bytes) = cache.native(&self.key)
            && let Ok(batch) = serde_json::from_slice::<Batch>(bytes)
            && batch.functions.iter().all(|f| f.blocks.is_empty() && f.slots.is_empty())
        {
            self.restored = true;
            Ok(batch)
        } else {
            self.original()
        }
    }

    /// Publish just the declarations and data of the verified unit. Native
    /// functions have their own entries with module-specific linkage keys.
    pub(crate) fn remember(&self, cache: &mut Cache, batch: &mut Batch) {
        if !self.restored {
            for f in &mut batch.functions {
                f.blocks.clear();
                f.slots.clear();
            }
            if let Ok(bytes) = serde_json::to_vec(batch) {
                cache.save_native(self.key, bytes);
            }
        }
    }
}

/// Use the stencil cache alone if the worker cannot identify its executable.
pub(crate) fn identity() -> Option<Key> {
    static EXECUTABLE: OnceLock<Option<Key>> = OnceLock::new();
    *EXECUTABLE.get_or_init(|| {
        let mut file = fs::File::open(std::env::current_exe().ok()?).ok()?;
        let mut digest = Sha256::new();
        std::io::copy(&mut file, &mut digest).ok()?;
        Some(digest.finalize().into())
    })
}

#[derive(Default)]
pub(crate) struct Cache {
    entries: BTreeMap<Key, Vec<u8>>,
    bytes: usize,
    dirty: bool,
}

pub(crate) struct Addition(Key, Vec<u8>);

/// Each compiler thread sees the same read-only input. A miss is returned
/// with its compiled function and committed in stable declaration order.
pub(crate) struct Lookup<'a> {
    source: &'a Cache,
    pub(crate) addition: Option<Addition>,
}

impl CacheKvStore for Lookup<'_> {
    fn get(&self, key: &[u8]) -> Option<Cow<'_, [u8]>> {
        self.source.entries.get(key).map(|bytes| Cow::Borrowed(bytes.as_slice()))
    }

    fn insert(&mut self, key: &[u8], value: Vec<u8>) {
        if !value.is_empty()
            && value.len() <= MAX_ENTRY
            && let Ok(key) = key.try_into()
        {
            self.addition = Some(Addition(key, value));
        }
    }
}

impl Cache {
    pub(crate) fn native(&self, key: &Key) -> Option<&[u8]> {
        self.entries.get(key).map(Vec::as_slice)
    }

    pub(crate) fn save_native(&mut self, key: Key, bytes: Vec<u8>) {
        if (1..=MAX_ENTRY).contains(&bytes.len()) {
            self.add(Addition(key, bytes));
        }
    }

    pub(crate) fn lookup(&self) -> Lookup<'_> {
        Lookup { source: self, addition: None }
    }

    pub(crate) fn add(&mut self, Addition(key, value): Addition) {
        if let Some(old) = self.entries.remove(&key) {
            self.bytes -= PREFIX + old.len();
        }
        let size = PREFIX + value.len();
        if self.entries.len() >= MAX_KEYS || self.bytes + size + MAGIC.len() + CHECKSUM > MAX_FILE {
            self.entries.clear();
            self.bytes = 0;
        }
        self.entries.insert(key, value);
        self.bytes += size;
        self.dirty = true;
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let (payload, digest) = bytes.split_at_checked(bytes.len().checked_sub(CHECKSUM)?)?;
        if bytes.len() > MAX_FILE || &Sha256::digest(payload)[..] != digest {
            return None;
        }
        let mut data = payload.strip_prefix(MAGIC)?;
        let mut cache = Self { bytes: data.len(), ..Self::default() };
        while !data.is_empty() {
            let (prefix, rest) = data.split_at_checked(PREFIX)?;
            let key: Key = prefix[..32].try_into().ok()?;
            let length = u32::from_le_bytes(prefix[32..].try_into().ok()?) as usize;
            if !(1..=MAX_ENTRY).contains(&length) || cache.entries.len() >= MAX_KEYS {
                return None;
            }
            let (value, rest) = rest.split_at_checked(length)?;
            if cache.entries.insert(key, value.to_vec()).is_some() {
                return None;
            }
            data = rest;
        }
        Some(cache)
    }

    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.bytes + MAGIC.len() + CHECKSUM);
        bytes.extend_from_slice(MAGIC);
        for (key, blob) in &self.entries {
            bytes.extend_from_slice(key);
            bytes.extend_from_slice(&(blob.len() as u32).to_le_bytes());
            bytes.extend_from_slice(blob);
        }
        bytes.extend_from_slice(&Sha256::digest(&bytes));
        bytes
    }

    fn read(path: &Path) -> Option<Self> {
        let info = fs::symlink_metadata(path).ok()?;
        if !info.is_file() || info.len() > MAX_FILE as u64 {
            return None;
        }
        let mut data = Vec::with_capacity(info.len() as usize);
        fs::File::open(path).ok()?.take(MAX_FILE as u64 + 1).read_to_end(&mut data).ok()?;
        Self::decode(&data)
    }

    pub(crate) fn open(path: &Path) -> Self {
        Self::read(path).unwrap_or_default()
    }

    // Publish only after the complete image links. A worker shares neither
    // live memory nor a writable cache handle with the program it executes.
    pub(crate) fn publish(&self, path: &Path) -> std::io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let Some(parent) = path.parent() else { return Ok(()) };
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(&self.encode())?;
        file.persist(path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(literal: i64) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "version":1, "target":target_lexicon::HOST.to_string(),
            "settings":{"optLevel":"speed","pic":false},
            "imports":[], "dataImports":[], "data":[],
            "functions":[{"signature":{"name":"answer","params":[],"returns":["i64"]},
                "export":true,"slots":[8],"blocks":[{"params":[],
                    "ops":[{"const":["i64",literal]}],"exit":{"return":[0]}}]}]
        }))
        .unwrap()
    }

    fn registered(bytes: &[u8]) -> Cache {
        let mut cache = Cache::default();
        let mut key = Unit::new([7; 32], bytes);
        let mut full = key.decode(&cache).unwrap();
        assert!(!key.restored);
        crate::validate::check_mode(&full, false).unwrap();
        key.remember(&mut cache, &mut full);
        Cache::decode(&cache.encode()).unwrap()
    }

    #[test]
    fn warm_declarations_skip_the_graph_but_keep_the_input_for_a_code_miss() {
        let bytes = source(42);
        let cache = registered(&bytes);
        let mut key = Unit::new([7; 32], &bytes);
        let saved = key.decode(&cache).unwrap();
        assert!(key.restored);
        assert_eq!(crate::validate::restored(&saved).unwrap(), ["answer"]);
        assert!(saved.functions[0].slots.is_empty() && saved.functions[0].blocks.is_empty());
        let complete = key.original().unwrap();
        assert_eq!(complete.functions[0].slots, [8]);
        assert_eq!(complete.functions[0].blocks.len(), 1);
    }

    #[test]
    fn a_different_worker_cannot_reuse_block_verification() {
        let bytes = source(42);
        let mut key = Unit::new([8; 32], &bytes);
        let full = key.decode(&registered(&bytes)).unwrap();
        assert!(!key.restored);
        assert_eq!(full.functions[0].blocks.len(), 1);
    }

    #[test]
    fn an_instruction_edit_with_identical_declarations_needs_verification() {
        let bytes = source(43);
        let mut key = Unit::new([7; 32], &bytes);
        let full = key.decode(&registered(&source(42))).unwrap();
        assert!(!key.restored);
        assert_eq!(full.functions[0].blocks.len(), 1);
    }

    fn sample() -> Cache {
        let mut cache = Cache::default();
        cache.add(Addition([1; 32], vec![1, 2, 3, 4]));
        cache
    }

    #[test]
    fn a_fresh_worker_can_read_a_committed_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache");
        sample().publish(&path).unwrap();
        let warm = Cache::open(&path);
        assert!(!warm.dirty);
        assert_eq!(warm.lookup().get(&[1; 32]).unwrap().as_ref(), [1, 2, 3, 4]);
    }

    #[test]
    fn changes_to_a_key_also_invalidate_the_file() {
        let mut bytes = sample().encode();
        bytes[MAGIC.len()] ^= 1;
        assert!(Cache::decode(&bytes).is_none());
    }

    #[test]
    fn a_truncated_entry_cannot_supply_native_code() {
        let mut bytes = sample().encode();
        bytes.truncate(bytes.len() - CHECKSUM - 1);
        bytes.extend_from_slice(&Sha256::digest(&bytes));
        assert!(Cache::decode(&bytes).is_none());
    }

    #[test]
    fn duplicate_keys_in_one_file_are_rejected() {
        let mut bytes = sample().encode();
        bytes.truncate(bytes.len() - CHECKSUM);
        bytes.extend_from_within(MAGIC.len()..);
        bytes.extend_from_slice(&Sha256::digest(&bytes));
        assert!(Cache::decode(&bytes).is_none());
    }

    #[test]
    fn replacement_accounts_for_only_one_copy() {
        let mut cache = sample();
        cache.add(Addition([1; 32], vec![42]));
        assert_eq!(cache.bytes, PREFIX + 1);
        assert_eq!(cache.encode().len(), MAGIC.len() + PREFIX + 1 + CHECKSUM);
    }

    #[test]
    fn a_full_cache_starts_another_bounded_generation() {
        let mut cache = sample();
        cache.bytes = MAX_FILE - CHECKSUM - MAGIC.len();
        cache.add(Addition([0; 32], vec![42]));
        assert!(cache.lookup().get(&[1; 32]).is_none());
        assert_eq!(cache.bytes, PREFIX + 1);
    }

    #[test]
    fn oversized_stencils_are_not_retained() {
        let cache = sample();
        let mut worker = cache.lookup();
        worker.insert(&[0; 32], vec![0; MAX_ENTRY + 1]);
        assert!(worker.addition.is_none());
    }

    #[test]
    fn a_second_context_finishes_from_the_on_disk_stencil() {
        use cranelift_codegen::control::ControlPlane;
        use cranelift_codegen::ir::{Function, InstBuilder};
        use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};

        let isa = crate::emit::isa(target_lexicon::HOST, false, "speed").unwrap();
        let mut function = Function::new();
        function.signature.call_conv = isa.default_call_conv();
        let mut builder_context = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut function, &mut builder_context);
        let first = builder.create_block();
        builder.switch_to_block(first);
        builder.ins().return_(&[]);
        builder.seal_all_blocks();
        builder.finalize();
        let mut cache = Cache::default();
        let mut entry = cache.lookup();
        let mut cold = cranelift_codegen::Context::for_function(function.clone());
        let (code, hit) = cold
            .compile_with_cache(isa.as_ref(), &mut entry, &mut ControlPlane::default())
            .unwrap();
        assert!(!hit);
        cache.add(entry.addition.unwrap());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache");
        cache.publish(&path).unwrap();
        let restored = Cache::open(&path);
        let mut warm = cranelift_codegen::Context::for_function(function);
        let (same, hit) = warm
            .compile_with_cache(isa.as_ref(), &mut restored.lookup(), &mut ControlPlane::default())
            .unwrap();
        assert!(hit);
        assert_eq!(code.code_buffer(), same.code_buffer());
    }
}
