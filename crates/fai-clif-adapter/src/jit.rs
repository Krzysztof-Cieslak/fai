//! Validate a set of trusted instruction batches and execute their two
//! entry closures in this worker process. The caller owns supervision.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::mpsc;

use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncOrDataId, Module, default_libcall_names};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::cache::{self, Cache, Unit};
use crate::ir::{Batch, Data, Fault, Result, Ty, VERSION};
use crate::{emit, runtime, validate};

mod image;
#[cfg(test)]
mod measurements;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request<T = Batch> {
    version: u32,
    units: Vec<T>,
    entry: String,
    builder: String,
    concurrent: bool,
    #[serde(default)]
    libraries: Vec<String>,
    arguments: Vec<String>,
}

// The exact JSON slice includes the target, settings, declarations, data,
// and every block. A hit avoids constructing the block graph in this child.
// The outer request (including arguments and libraries) is always fresh.
fn decode<'a>(bytes: &'a [u8], cache: Option<&Cache>) -> Result<(Request, Vec<Unit<'a>>)> {
    let Some(cache) = cache else {
        return Ok((serde_json::from_slice(bytes).map_err(Fault::new)?, vec![]));
    };
    let raw: Request<&serde_json::value::RawValue> =
        serde_json::from_slice(bytes).map_err(Fault::new)?;
    let identity = if raw.units.len() >= 128 { cache::identity() } else { None };
    let mut sources = Vec::new();
    let mut units = Vec::with_capacity(raw.units.len());
    for value in raw.units {
        let source = value.get().as_bytes();
        if let Some(id) = identity {
            let mut unit = Unit::new(id, source);
            units.push(unit.decode(cache)?);
            sources.push(unit);
        } else {
            units.push(serde_json::from_slice(source).map_err(Fault::new)?);
        }
    }
    Ok((
        Request {
            version: raw.version,
            units,
            entry: raw.entry,
            builder: raw.builder,
            concurrent: raw.concurrent,
            libraries: raw.libraries,
            arguments: raw.arguments,
        },
        sources,
    ))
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
    units: &[Unit<'_>],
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
    for (ordinal, batch) in request.units.iter().enumerate() {
        let names = if units.get(ordinal).is_some_and(|unit| unit.restored) {
            validate::restored(batch)?
        } else {
            validate::check_mode(batch, false)?
        };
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
    opt_level: &str,
    functions: runtime::Addresses,
    data: runtime::Addresses,
) -> Result<JITBuilder> {
    let isa = emit::isa(target_lexicon::HOST, false, opt_level)?;
    let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
    for (name, pointer) in functions.into_iter().chain(data) {
        builder.symbol(name, pointer);
    }
    Ok(builder)
}

fn link(
    request: &mut Request,
    builder: JITBuilder,
    units: &[Unit<'_>],
    mut cache: Option<(&Path, Cache)>,
    ticket: Option<&image::Ticket>,
) -> Result<(JITModule, i64, i64)> {
    let mut module = JITModule::new(builder);
    let mut recorder = image::Recorder::default();
    emit::jit(
        &mut module,
        &request.units,
        units,
        cache.as_mut().map(|(_, c)| c),
        ticket.map(|_| &mut recorder as &mut dyn emit::Recorder),
    )?;
    module.finalize_definitions().map_err(Fault::new)?;
    let entry = address(&module, &request.entry)?;
    let runtime = address(&module, &request.builder)?;
    if let Some(ticket) = ticket {
        ticket.publish(&module, recorder, request);
    }
    if let Some((path, mut cache)) = cache {
        for (unit, batch) in units.iter().zip(&mut request.units) {
            unit.remember(&mut cache, batch);
        }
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
        let mut request: Request = serde_json::from_slice(bytes).map_err(Fault::new)?;
        let functions = runtime::functions();
        let data = runtime::data();
        let external = validate_request(&request, &[], &functions, &data)?;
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
        let builder = builder(&request.units[0].settings.opt_level, functions, data)?;
        let (module, entry, runtime) = link(&mut request, builder, &[], None, None)?;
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Invocation {
    version: u32,
    image: String,
    arguments: Vec<String>,
}

/// Each leaf supplies fresh arguments and the digest of the immutable suite
/// file. Only a previously checked, self-contained link may answer by digest.
pub(crate) fn shared(bytes: &[u8], execution: Execution, storage: &Path) -> Result<i32> {
    let job: Invocation = serde_json::from_slice(bytes).map_err(Fault::new)?;
    if !matches!(execution, Execution::Cancellable { .. })
        || job.version != VERSION
        || job.image.len() != 64
        || !job.image.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Fault::new("invalid shared test invocation"));
    }
    let ticket = image::Ticket::new(&job.image, storage);
    if let Some(saved) = &ticket
        && let Some((_module, entry, runtime)) = saved.load()
    {
        return execute(&job.arguments, true, execution, entry, runtime);
    }
    let source = crate::read(&storage.with_file_name("jit-suite.json"))?;
    if format!("{:x}", Sha256::digest(&source)) != job.image {
        return Err(Fault::new("changed test image"));
    }
    prepare(&source, execution, Some(storage), Some(job.arguments), ticket)
}

pub(crate) fn run(bytes: &[u8], execution: Execution, storage: Option<&Path>) -> Result<i32> {
    let discovery = storage
        .filter(|_| matches!(execution, Execution::NoForeign) && bytes.len() < 1 << 20)
        .map(|path| path.with_file_name("jit-discovery.bin"));
    prepare(bytes, execution, discovery.as_deref().or(storage), None, None)
}

fn prepare(
    bytes: &[u8],
    execution: Execution,
    storage: Option<&Path>,
    arguments: Option<Vec<String>>,
    ticket: Option<image::Ticket>,
) -> Result<i32> {
    let cache = storage.map(|path| (path, Cache::open(path)));
    let (mut request, units) = decode(bytes, cache.as_ref().map(|(_, c)| c))?;
    let functions = runtime::functions();
    let data = runtime::data();
    let external = validate_request(&request, &units, &functions, &data)?;
    if arguments.is_some() && (!request.libraries.is_empty() || !request.arguments.is_empty()) {
        return Err(Fault::new(
            "shared tests require a self-contained image with no saved arguments",
        ));
    }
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
    let mut builder = builder(&request.units[0].settings.opt_level, functions, data)?;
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
    let (_image, entry, runtime) = link(&mut request, builder, &units, cache, ticket.as_ref())?;
    #[cfg(test)]
    if let Execution::Measure { symbol, input, output } = execution {
        let function = address(&_image, &symbol)?;
        output.send(measurements::observe(function, input)).map_err(Fault::new)?;
        return Ok(0);
    }
    execute(
        arguments.as_deref().unwrap_or(&request.arguments),
        request.concurrent,
        execution,
        entry,
        runtime,
    )
}

fn execute(
    arguments: &[String],
    concurrent: bool,
    execution: Execution,
    entry: i64,
    runtime: i64,
) -> Result<i32> {
    fai_runtime::with_program_args(arguments, || {
        if let Execution::Cancellable { ready, cancellation } = execution {
            ready.send(()).map_err(|_| Fault::new("JIT supervisor unavailable"))?;
            Ok(fai_runtime::run_entry_cancellable(entry, runtime, cancellation))
        } else if concurrent {
            Ok(fai_runtime::run_entry_concurrent(entry, runtime))
        } else {
            Ok(fai_runtime::run_entry(entry, runtime))
        }
    })
}
