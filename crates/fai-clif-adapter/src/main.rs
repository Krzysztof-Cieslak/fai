//! Private AOT adapter. Only trusted compiler processes may supply instructions.

mod emit;
mod ir;
mod validate;

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use ir::{Batch, Fault, Result, VERSION};
use serde_json::{Value, json};

const MAX_BYTES: u64 = 64 << 20;
const MAX_BATCHES: usize = 32;

fn run(input: &Path, output: &Path) -> Result<Value> {
    let start = Instant::now();
    let mut source = Vec::new();
    fs::File::open(input)
        .map_err(Fault::new)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut source)
        .map_err(Fault::new)?;
    if source.len() as u64 > MAX_BYTES {
        return Err(Fault::new("batch exceeds 64 MiB"));
    }
    let read = start.elapsed();
    let batch: Batch = serde_json::from_slice(&source).map_err(Fault::new)?;
    let symbols = validate::check(&batch)?;
    let validated = start.elapsed().as_nanos();
    let start = Instant::now();
    let object = emit::object(&batch)?;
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
    Ok(json!({
        "version": VERSION, "ok": true, "objectBytes": object.len(), "symbols": symbols,
        "inputBytes": source.len(), "readAndValidateNs": validated, "compileNs": compiled,
        "readNs": read.as_nanos(), "validateNs": validated - read.as_nanos(), "writeNs": written
    }))
}

// Keep a separate object and validation context for every definition.
// The caller publishes cache entries only after the complete run succeeds.
fn requests(args: &[OsString]) -> Result<Vec<Value>> {
    match args {
        [flag, pairs @ ..] if flag == "--many" => {
            if pairs.is_empty() || !pairs.len().is_multiple_of(2) || pairs.len() > MAX_BATCHES * 2 {
                return Err(Fault::new("expected 1 to 32 input/output pairs after --many"));
            }
            pairs
                .chunks_exact(2)
                .enumerate()
                .map(|(i, paths)| {
                    run(Path::new(&paths[0]), Path::new(&paths[1])).map_err(|mut error| {
                        error.message = format!("batch {i}: {}", error.message);
                        error
                    })
                })
                .collect()
        }
        [input, output] => run(Path::new(input), Path::new(output)).map(|value| vec![value]),
        _ => Err(Fault::new("expected BATCH.json OUTPUT.o")),
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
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
