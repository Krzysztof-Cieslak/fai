//! Private AOT adapter. Only trusted compiler processes may supply instructions.

mod emit;
mod ir;
mod validate;

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use ir::{Batch, Fault, Result, VERSION};
use serde_json::{Value, json};

const MAX_BYTES: u64 = 64 << 20;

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
    let batch: Batch = serde_json::from_slice(&source).map_err(Fault::new)?;
    let symbols = validate::check(&batch)?;
    let validated = start.elapsed().as_nanos();
    let start = Instant::now();
    let object = emit::object(&batch)?;
    let compiled = start.elapsed().as_nanos();
    let mut file =
        OpenOptions::new().create_new(true).write(true).open(output).map_err(Fault::new)?;
    if let Err(error) = file.write_all(&object) {
        drop(file);
        let _ = fs::remove_file(output);
        return Err(Fault::new(error));
    }
    Ok(json!({
        "version": VERSION, "ok": true, "objectBytes": object.len(), "symbols": symbols,
        "inputBytes": source.len(), "readAndValidateNs": validated, "compileNs": compiled
    }))
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [input, output] => run(Path::new(input), Path::new(output)),
        _ => Err(Fault::new("expected BATCH.json OUTPUT.o")),
    };
    match result {
        Ok(response) => {
            println!("{response}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!("{}", json!({"version": VERSION, "ok": false, "error": error}));
            ExitCode::FAILURE
        }
    }
}
