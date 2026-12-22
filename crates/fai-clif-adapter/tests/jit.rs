//! Exercise the isolated JIT boundary, including symbol and calling-convention checks.

#![cfg(all(target_arch = "x86_64", target_os = "linux", target_env = "gnu"))]

use std::fs;
use std::process::Command;

use serde_json::{Value, json};

fn unit(cell: &str, arity: u64) -> Value {
    let words = [1_u64 << 38, 0, 48, 0, arity, 0];
    let bytes: Vec<_> = words.into_iter().flat_map(u64::to_le_bytes).collect();
    json!({
        "version":1, "target":"x86_64-unknown-linux-gnu",
        "settings":{"optLevel":"speed","pic":false},
        "imports":[], "dataImports":["FAI_CLOSURE_DESC"],
        "data":[{"name":cell,"export":true,"writable":false,"align":8,"bytes":bytes,
                 "relocations":[[8,"FAI_CLOSURE_DESC"],[24,"private"]]}],
        "functions":[{"signature":{"name":"private","params":["i64","i64"],"returns":["i64"]},
            "slots":[],"export":false,
            "blocks":[{"params":["i64","i64"],"ops":[{"const":["i64",1]}],"exit":{"return":[2]}}]}]
    })
}

fn image() -> Value {
    json!({"version":1,"units":[unit("entry",1),unit("runtime",0)],
           "entry":"entry","builder":"runtime","concurrent":false,"arguments":[]})
}

#[track_caller]
fn invoke(input: &Value) -> std::process::Output {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("image.json");
    fs::write(&file, input.to_string()).unwrap();
    Command::new(env!("CARGO_BIN_EXE_fai-clif-adapter")).arg("--jit").arg(file).output().unwrap()
}

#[track_caller]
fn reject(input: &Value, message: &str) {
    let out = invoke(input);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty());
    let error: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert!(error["error"]["message"].as_str().unwrap().contains(message), "{error}");
}

#[test]
fn private_names_repeat_in_independent_units() {
    let output = invoke(&image());
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
}

#[test]
fn scheduled_entry_uses_a_fresh_runtime() {
    let mut program = image();
    program["concurrent"] = json!(true);
    let output = invoke(&program);
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn invalid_closure_arity_is_rejected_before_calling() {
    let mut program = image();
    program["units"][0]["data"][0]["bytes"][32] = json!(2);
    reject(&program, "invalid JIT entry closure");
}

#[test]
fn different_targets_cannot_share_an_image() {
    let mut program = image();
    program["units"][1]["target"] = json!("other");
    reject(&program, "unsupported adapter version or target");
}

#[test]
fn a_relative_library_never_uses_the_worker_directory() {
    let mut program = image();
    program["libraries"] = json!(["./example.so"]);
    reject(&program, "JIT libraries require absolute paths");
}

#[test]
fn an_explicit_missing_library_fails_even_if_unused() {
    let dir = tempfile::tempdir().unwrap();
    let mut program = image();
    program["libraries"] = json!([dir.path().join("absent.so")]);
    reject(&program, "could not load native library");
}

#[test]
fn units_must_agree_on_imported_native_signatures() {
    let mut program = image();
    program["units"][0]["imports"] = json!([{"name":"helper","params":[],"returns":[]}]);
    program["units"][1]["imports"] = json!([{"name":"helper","params":["i64"],"returns":[]}]);
    reject(&program, "inconsistent imported signatures");
}

#[test]
fn unresolved_function_is_a_structured_error() {
    let mut program = image();
    program["units"][0]["imports"] = json!([{"name":"missing","params":[],"returns":[]}]);
    reject(&program, "unresolved JIT function");
}

#[test]
fn data_cannot_be_imported_as_a_function() {
    let mut program = image();
    program["units"][0]["imports"] = json!([{"name":"runtime","params":[],"returns":[]}]);
    reject(&program, "unresolved JIT function");
}

#[test]
fn imports_must_match_their_definition_in_another_unit() {
    let mut program = image();
    program["units"][0]["imports"] = json!([{"name":"callee","params":[],"returns":[]}]);
    program["units"][1]["functions"][0]["signature"]["name"] = json!("callee");
    program["units"][1]["functions"][0]["export"] = json!(true);
    program["units"][1]["data"][0]["relocations"][1][1] = json!("callee");
    reject(&program, "incompatible JIT import signature");
}

#[test]
fn duplicate_export_is_rejected() {
    let mut program = image();
    program["units"][1]["data"][0]["name"] = json!("entry");
    reject(&program, "conflicting JIT export");
}
