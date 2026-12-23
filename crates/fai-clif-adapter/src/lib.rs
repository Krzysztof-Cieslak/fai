//! Private native adapter. Only trusted compiler processes may supply instructions.

mod cache;
mod emit;
mod ir;
mod jit;
mod runtime;
mod supervision;
mod validate;

#[cfg(feature = "test-images")]
pub use jit::TestImage;

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use ir::{Batch, Fault, Result, VERSION};
use rayon::prelude::*;
use serde_json::{Value, json};

const MAX_BYTES: u64 = 64 << 20;
const MAX_BATCHES: usize = 32;

fn read(input: &Path) -> Result<Vec<u8>> {
    let mut source = Vec::new();
    fs::File::open(input)
        .map_err(Fault::new)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut source)
        .map_err(Fault::new)?;
    if source.len() as u64 > MAX_BYTES {
        return Err(Fault::new("batch exceeds 64 MiB"));
    }
    Ok(source)
}

fn run(input: &Path, output: &Path, inspect: bool) -> Result<Value> {
    let start = Instant::now();
    let source = read(input)?;
    let read = start.elapsed();
    let batch: Batch = serde_json::from_slice(&source).map_err(Fault::new)?;
    let symbols = validate::check(&batch)?;
    let validated = start.elapsed().as_nanos();
    let start = Instant::now();
    let mut inspection = inspect.then(Vec::new);
    let object = emit::object(&batch, inspection.as_mut())?;
    let compiled = start.elapsed().as_nanos();
    let start = Instant::now();
    let mut file =
        OpenOptions::new().create_new(true).write(true).open(output).map_err(Fault::new)?;
    if let Err(error) = file.write_all(&object) {
        drop(file);
        let _ = fs::remove_file(output);
        return Err(Fault::new(error));
    }
    drop(file);
    let written = start.elapsed().as_nanos();
    let mut response = json!({
        "version": VERSION, "ok": true, "objectBytes": object.len(), "symbols": symbols,
        "inputBytes": source.len(), "readAndValidateNs": validated, "compileNs": compiled,
        "readNs": read.as_nanos(), "validateNs": validated - read.as_nanos(), "writeNs": written
    });
    if let Some(text) = inspection {
        response["ir"] = json!(text);
    }
    Ok(response)
}

// Keep a separate object and validation context for every definition.
// The caller publishes cache entries only after the complete run succeeds.
fn requests(args: &[OsString]) -> Result<Vec<Value>> {
    match args {
        [flag, pairs @ ..] if flag == "--many" => {
            if pairs.is_empty() || !pairs.len().is_multiple_of(2) || pairs.len() > MAX_BATCHES * 2 {
                return Err(Fault::new("expected 1 to 32 input/output pairs after --many"));
            }
            let mut outputs = std::collections::BTreeSet::new();
            if !pairs.chunks_exact(2).all(|pair| outputs.insert(&pair[1]))
                || pairs.chunks_exact(2).any(|pair| outputs.contains(&pair[0]))
            {
                return Err(Fault::new("conflicting batch paths"));
            }
            // Complete the indexed jobs before selecting the first error.
            // The reply order and reported batch are independent of scheduling.
            let results: Vec<Result<Value>> = pairs
                .par_chunks_exact(2)
                .enumerate()
                .map(|(i, paths)| {
                    run(Path::new(&paths[0]), Path::new(&paths[1]), false).map_err(|mut error| {
                        error.message = format!("batch {i}: {}", error.message);
                        error
                    })
                })
                .collect();
            results.into_iter().collect()
        }
        [flag, input, output] if flag == "--inspect-ir" => {
            run(Path::new(input), Path::new(output), true).map(|value| vec![value])
        }
        [input, output] => run(Path::new(input), Path::new(output), false).map(|value| vec![value]),
        _ => Err(Fault::new("expected BATCH.json OUTPUT.o")),
    }
}

/// Serve the private adapter command in its own worker process.
pub fn command() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [flag, request, options @ ..] = args.as_slice()
        && (flag == "--jit" || flag == "--jit-pure" || flag == "--jit-bounded")
    {
        fai_runtime::worker_limits::apply_run_limits();
        let request = Path::new(request);
        let (options, cache) = match options {
            [rest @ .., option]
                if option == "--session-cache"
                    && request.extension().is_some_and(|e| e == "json") =>
            {
                (rest, Some(request.with_file_name("jit-functions.bin")))
            }
            _ => (options, None),
        };
        let outcome = if flag == "--jit-bounded" {
            supervision::run(request, options, cache.as_deref())
        } else if options.is_empty() {
            let policy = if flag == "--jit-pure" {
                jit::Execution::NoForeign
            } else {
                jit::Execution::Ordinary
            };
            read(request).and_then(|bytes| jit::run(&bytes, policy, cache.as_deref()))
        } else {
            Err(Fault::new("unexpected JIT options"))
        };
        return match outcome {
            Ok(status) => ExitCode::from(u8::try_from(status).unwrap_or(1)),
            Err(error) => {
                eprintln!("{}", json!({"version": VERSION, "ok": false, "error": error}));
                ExitCode::FAILURE
            }
        };
    }
    match requests(&args) {
        Ok(responses) => {
            for response in responses {
                println!("{response}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!("{}", json!({"version": VERSION, "ok": false, "error": error}));
            ExitCode::FAILURE
        }
    }
}
