//! Validate a set of trusted instruction batches and execute their two
//! entry closures in this worker process. The caller owns supervision.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::mpsc;

use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncOrDataId, Module, default_libcall_names};
use serde::Deserialize;

use crate::ir::{Batch, Data, Fault, Result, Ty, VERSION};
use crate::{cache::Cache, emit, runtime, validate};

#[cfg(test)]
mod measurements;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u32,
    units: Vec<Batch>,
    entry: String,
    builder: String,
    concurrent: bool,
    #[serde(default)]
    libraries: Vec<String>,
    arguments: Vec<String>,
}

fn closure(batch: &Batch, data: &Data, arity: u64) -> Result<()> {
    let expected = [1_u64 << 38, 0, 48, 0, arity, 0];
    let bytes: Vec<_> = expected.into_iter().flat_map(u64::to_le_bytes).collect();
    let valid = matches!(data.relocations.as_slice(), [(8, desc), (24, code)]
    if desc == "FAI_CLOSURE_DESC" && batch.functions.iter().any(|f| {
        let sig = &f.signature;
        sig.name == *code && !sig.tail && sig.params == [Ty::I64, Ty::I64]
            && sig.returns == [Ty::I64]
    }));
    if !data.export || data.writable || data.align < 8 || bytes != data.bytes || !valid {
        return Err(Fault::new("invalid JIT entry closure").at(&data.name));
    }
    Ok(())
}

fn validate_request<'a>(
    request: &'a Request,
    functions: &runtime::Addresses,
    data: &runtime::Addresses,
) -> Result<BTreeSet<&'a str>> {
    if request.version != VERSION || request.units.is_empty() || request.entry == request.builder {
        return Err(Fault::new("invalid JIT request"));
    }
    let mut exports = BTreeSet::new();
    let mut signatures = BTreeMap::new();
    let mut values = BTreeSet::new();
    let mut external = BTreeSet::new();
    let mut imports = BTreeMap::new();
    for batch in &request.units {
        let names = validate::check_mode(batch, false)?;
        if batch.settings.opt_level != request.units[0].settings.opt_level {
            return Err(Fault::new("inconsistent JIT settings"));
        }
        for name in names {
            if functions.contains_key(name) || data.contains_key(name) || !exports.insert(name) {
                return Err(Fault::new("conflicting JIT export").at(name));
            }
        }
        for f in batch.functions.iter().filter(|f| f.export) {
            signatures.insert(f.signature.name.as_str(), &f.signature);
        }
        for d in batch.data.iter().filter(|d| d.export) {
            values.insert(d.name.as_str());
            if d.name == request.entry || d.name == request.builder {
                closure(batch, d, u64::from(d.name == request.entry))?;
            }
        }
    }
    for batch in &request.units {
        for sig in &batch.imports {
            if imports.insert(&sig.name, sig).is_some_and(|earlier| earlier != sig) {
                return Err(Fault::new("inconsistent imported signatures").at(&sig.name));
            }
            if let Some(provided) = signatures.get(sig.name.as_str()) {
                if *provided != sig {
                    return Err(Fault::new("incompatible JIT import signature").at(&sig.name));
                }
            } else if sig.tail || sig.returns.len() > 2 {
                // Only a matching compiler unit can supply a private or
                // wide direct entry, even with the ordinary ARM64 ABI.
                return Err(
                    Fault::new("missing JIT definition for wide or private call").at(&sig.name)
                );
            } else if !functions.contains_key(sig.name.as_str()) {
                if values.contains(sig.name.as_str()) || data.contains_key(sig.name.as_str()) {
                    return Err(Fault::new("unresolved JIT function").at(&sig.name));
                }
                external.insert(sig.name.as_str());
            }
        }
        for name in &batch.data_imports {
            if !values.contains(name.as_str()) && !data.contains_key(name.as_str()) {
                return Err(Fault::new("unresolved JIT data").at(name));
            }
        }
    }
    if !values.contains(request.entry.as_str()) || !values.contains(request.builder.as_str()) {
        return Err(Fault::new("missing JIT entry or runtime builder"));
    }
    if request.libraries.iter().any(|name| !std::path::Path::new(name).is_absolute()) {
        return Err(Fault::new("JIT libraries require absolute paths"));
    }
    Ok(external)
}

fn address(module: &JITModule, name: &str) -> Result<fai_runtime::Value> {
    let Some(FuncOrDataId::Data(id)) = module.get_name(name) else {
        return Err(Fault::new("missing linked JIT closure").at(name));
    };
    Ok(module.get_finalized_data(id).0 as usize as i64)
}

pub(crate) enum Execution {
    Ordinary,
    NoForeign,
    Cancellable {
        ready: mpsc::Sender<()>,
        cancellation: mpsc::Receiver<()>,
    },
    #[cfg(test)]
    Measure {
        symbol: String,
        input: i64,
        output: mpsc::Sender<serde_json::Value>,
    },
}

fn builder(
    request: &Request,
    functions: runtime::Addresses,
    data: runtime::Addresses,
) -> Result<JITBuilder> {
    let isa = emit::isa(target_lexicon::HOST, false, &request.units[0].settings.opt_level)?;
    let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
    for (name, pointer) in functions.into_iter().chain(data) {
        builder.symbol(name, pointer);
    }
    Ok(builder)
}

fn link(
    request: &Request,
    builder: JITBuilder,
    storage: Option<&Path>,
) -> Result<(JITModule, i64, i64)> {
    let mut module = JITModule::new(builder);
    let mut cache = storage.map(Cache::open);
    emit::jit(&mut module, &request.units, cache.as_mut())?;
    module.finalize_definitions().map_err(Fault::new)?;
    let entry = address(&module, &request.entry)?;
    let runtime = address(&module, &request.builder)?;
    if let (Some(cache), Some(path)) = (cache, storage) {
        // A cache is optional, including when the private directory is full.
        let _ = cache.publish(path);
    }
    Ok((module, entry, runtime))
}

/// A trusted compiler test image. Holding the module keeps its code and
/// data live for the entire period in which the test applies its closures.
#[cfg(feature = "test-images")]
pub struct TestImage {
    module: JITModule,
    symbols: BTreeSet<String>,
    entry: i64,
    runtime: i64,
    concurrent: bool,
}

#[cfg(feature = "test-images")]
impl TestImage {
    /// Link the checked exports of a compiler-generated fixture in a fresh
    /// test process. The image must require no foreign code or arguments.
    /// As in the normal worker, instructions must come from a trusted compiler.
    pub fn prepare(bytes: &[u8]) -> std::result::Result<Self, String> {
        Self::validated(bytes).map_err(|fault| format!("{fault:?}"))
    }

    fn validated(bytes: &[u8]) -> Result<Self> {
        let request: Request = serde_json::from_slice(bytes).map_err(Fault::new)?;
        let functions = runtime::functions();
        let data = runtime::data();
        let external = validate_request(&request, &functions, &data)?;
        if !external.is_empty() || !request.libraries.is_empty() || !request.arguments.is_empty() {
            return Err(Fault::new("retained test images require ordinary runtime imports only"));
        }
        let mut symbols = BTreeSet::new();
        for unit in &request.units {
            for value in &unit.data {
                if value.export && value.name.ends_with("_closure") {
                    let word = value.bytes.get(32..40).and_then(|raw| raw.try_into().ok());
                    let arity = u64::from_le_bytes(
                        word.ok_or_else(|| Fault::new("missing closure arity"))?,
                    );
                    closure(unit, value, arity)?;
                    symbols.insert(value.name.clone());
                }
            }
        }
        let builder = builder(&request, functions, data)?;
        let (module, entry, runtime) = link(&request, builder, None)?;
        Ok(Self { module, symbols, entry, runtime, concurrent: request.concurrent })
    }

    /// Resolve an exported uniform closure, valid only while the image lives.
    pub fn function(&self, name: &str) -> Option<fai_runtime::Value> {
        if !self.symbols.contains(name) {
            return None;
        }
        address(&self.module, name).ok()
    }

    /// Run a complete fixture through the validated launcher and builder.
    pub fn run(self) -> i32 {
        self.run_with_args(&[])
    }

    /// Invoke a test harness with its own generator and case arguments.
    pub fn run_with_args(self, arguments: &[String]) -> i32 {
        fai_runtime::with_program_args(arguments, || {
            if self.concurrent {
                fai_runtime::run_entry_concurrent(self.entry, self.runtime)
            } else {
                fai_runtime::run_entry(self.entry, self.runtime)
            }
        })
    }
}

pub(crate) fn run(bytes: &[u8], execution: Execution, storage: Option<&Path>) -> Result<i32> {
    let request: Request = serde_json::from_slice(bytes).map_err(Fault::new)?;
    let functions = runtime::functions();
    let data = runtime::data();
    let external = validate_request(&request, &functions, &data)?;
    #[cfg(test)]
    if let Execution::Measure { symbol, .. } = &execution {
        if !external.is_empty() || !request.libraries.is_empty() || request.concurrent {
            return Err(Fault::new(
                "measurements require a serial image without foreign functions",
            ));
        }
        measurements::validate(&request, symbol)?;
    }
    // Loading a shared library can run its initializers. A pure probe may
    // retain a foreign function in an uncalled closure, but cannot invoke it.
    let resolver = if matches!(execution, Execution::NoForeign) {
        None
    } else {
        fai_runtime::native_libraries::load(&request.libraries).map_err(Fault::new)?
    };
    let mut builder = builder(&request, functions, data)?;
    for name in external {
        let pointer = if matches!(execution, Execution::NoForeign) {
            fai_runtime::discovery_foreign_address()
        } else {
            resolver
                .as_ref()
                .and_then(|lookup| lookup(name))
                .ok_or_else(|| Fault::new("unresolved JIT function").at(name))?
        };
        builder.symbol(name, pointer);
    }
    let (_image, entry, runtime) = link(&request, builder, storage)?;
    #[cfg(test)]
    if let Execution::Measure { symbol, input, output } = execution {
        let function = address(&_image, &symbol)?;
        output.send(measurements::observe(function, input)).map_err(Fault::new)?;
        return Ok(0);
    }
    fai_runtime::with_program_args(&request.arguments, || {
        if let Execution::Cancellable { ready, cancellation } = execution {
            ready.send(()).map_err(|_| Fault::new("JIT supervisor unavailable"))?;
            Ok(fai_runtime::run_entry_cancellable(entry, runtime, cancellation))
        } else if request.concurrent {
            Ok(fai_runtime::run_entry_concurrent(entry, runtime))
        } else {
            Ok(fai_runtime::run_entry(entry, runtime))
        }
    })
}
