//! Export the embedded native link inputs and standard sources for a Fai compiler.

use std::error::Error;
use std::fs;
use std::path::PathBuf;

use fai_runtime as rt;
use serde_json::json;

include!(concat!(env!("OUT_DIR"), "/runtime_libraries.rs"));

fn main() -> Result<(), Box<dyn Error>> {
    let directory = PathBuf::from(std::env::args_os().nth(1).ok_or("expected output directory")?);
    let compiler = fai_driver::build_info();
    if !matches!(
        compiler.target,
        "x86_64-unknown-linux-gnu"
            | "aarch64-unknown-linux-gnu"
            | "x86_64-apple-darwin"
            | "aarch64-apple-darwin"
            | "x86_64-pc-windows-msvc"
            | "aarch64-pc-windows-msvc"
    ) {
        return Err(format!("unsupported native SDK target {}", compiler.target).into());
    }
    fs::create_dir(&directory)?;
    let lib = directory.join("lib");
    fs::create_dir(&lib)?;
    let archive = if cfg!(target_env = "msvc") { "fai_runtime.lib" } else { "libfai_runtime.a" };
    fs::write(lib.join(archive), include_bytes!(env!("FAI_RUNTIME_ARCHIVE")))?;
    for (name, bytes) in RUNTIME_LIBRARIES {
        fs::write(lib.join(name), bytes)?;
    }
    let mut flags: Vec<_> = env!("FAI_RUNTIME_NATIVE_LIBS").split_whitespace().collect();
    if cfg!(target_os = "linux") && flags.is_empty() {
        flags.extend(["-lpthread", "-ldl", "-lm"]);
    }
    for (name, source) in fai_types::std_lib::STD_SOURCES {
        let path = directory.join("std").join(name);
        fs::create_dir_all(path.parent().ok_or("invalid standard-library path")?)?;
        fs::write(path, source)?;
    }
    // The generated code embeds these offsets and flags in its data and instructions.
    // Serialize the runtime's actual constants to keep the contract testable.
    let layout = json!({
        "wordBytes": size_of::<rt::Value>(),
        "unit": rt::FAI_UNIT,
        "header": {"rc": rt::RC_OFFSET, "descriptor": rt::DESC_OFFSET, "size": rt::SIZE_OFFSET,
            "immortal": rt::IMMORTAL_RC, "shared": rt::MT_FLAG, "stateMask": rt::RC_STATE_MASK},
        "data": {"tag": rt::DATA_TAG_OFFSET, "fields": rt::DATA_FIELDS_OFFSET},
        "compact": {"bit": rt::COMPACT_DATA, "tagShift": rt::COMPACT_TAG_SHIFT,
            "fields": rt::COMPACT_FIELDS_OFFSET, "countShift": rt::COMPACT_FIELDS_SHIFT,
            "scalarShift": rt::COMPACT_SCALARS_SHIFT},
        "string": {"length": rt::STRING_LEN_OFFSET, "bytes": rt::STRING_BYTES_OFFSET,
            "sliceBase": rt::SLICE_BASE_OFFSET, "sliceOffset": rt::SLICE_OFFSET_OFFSET},
        "array": {"length": rt::ARRAY_LEN_OFFSET, "elements": rt::ARRAY_ELEMS_OFFSET},
        "closure": {"code": rt::CLOSURE_CODE_OFFSET, "arity": rt::CLOSURE_ARITY_OFFSET,
            "captures": rt::CLOSURE_ENV_COUNT_OFFSET, "env": rt::CLOSURE_ENV_OFFSET},
        "partial": {"function": rt::PAP_FUNC_OFFSET, "count": rt::PAP_NARGS_OFFSET,
            "arguments": rt::PAP_ARGS_OFFSET},
        "int": rt::INT_VALUE_OFFSET, "float": rt::FLOAT_VALUE_OFFSET
    });
    fs::write(directory.join("runtime-abi.json"), serde_json::to_vec_pretty(&layout)?)?;
    println!(
        "{}",
        json!({
            "schemaVersion": 1, "runtimeAbiVersion": 1, "compiler": compiler,
            "allocationCounters": rt::ALLOCATION_STATS_ENABLED, "nativeFlags": flags,
            "archive": archive
        })
    );
    Ok(())
}
