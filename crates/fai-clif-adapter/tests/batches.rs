//! Exercise the private process boundary, including partial-output prevention.

use std::fs;
use std::path::Path;
use std::process::Command;

use object::{Object, ObjectSection, ObjectSymbol};
use serde_json::{Value, json};

fn sample() -> Value {
    json!({
        "version": 1, "target": target_lexicon::HOST.to_string(),
        "settings": {"optLevel": "speed", "pic": !cfg!(all(windows, target_arch = "aarch64"))},
        "imports": [], "dataImports": [], "data": [],
        "functions": [{
            "signature": {"name":"answer", "params":["i64"], "returns":["i64"]},
            "export": true, "slots": [],
            "blocks": [{"params":["i64"],"ops":[{"const":["i64",1]},{"bin":["add",0,1]}],
                        "exit":{"return":[2]}}]
        }]
    })
}

#[track_caller]
fn run(directory: &Path, batch: &[u8], success: bool) -> Value {
    let input = directory.join("in.json");
    fs::write(&input, batch).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_fai-clif-adapter"))
        .arg(input)
        .arg(directory.join("out.o"))
        .output()
        .unwrap();
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!("no structured response: {e}, {}", String::from_utf8_lossy(&output.stderr))
    });
    assert_eq!(reply["version"], 1);
    assert_eq!(reply["ok"], success, "{reply}");
    assert_eq!(output.status.code(), Some(if success { 0 } else { 1 }), "{reply}");
    reply
}

#[track_caller]
fn reject(batch: Value, message: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let result = run(dir.path(), &serde_json::to_vec(&batch).unwrap(), false);
    assert!(!dir.path().join("out.o").exists());
    let fault = &result["error"];
    assert!(fault["message"].as_str().unwrap().contains(message), "{fault}");
    fault.clone()
}

#[track_caller]
fn compile(batch: Value) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let result = run(dir.path(), &serde_json::to_vec(&batch).unwrap(), true);
    let bytes = fs::read(dir.path().join("out.o")).unwrap();
    assert_eq!(result["objectBytes"], bytes.len());
    assert_eq!(result["symbols"][0], "answer");
    bytes
}

#[test]
fn inspection_keeps_verified_instruction_order_and_object_bytes() {
    let batch = sample();
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("in.json");
    let inspected = dir.path().join("inspected.o");
    let ordinary = run(dir.path(), &serde_json::to_vec(&batch).unwrap(), true);
    assert!(ordinary.get("ir").is_none());
    let output = Command::new(env!("CARGO_BIN_EXE_fai-clif-adapter"))
        .arg("--inspect-ir")
        .arg(input)
        .arg(&inspected)
        .output()
        .unwrap();
    assert!(output.status.success());
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["symbols"], ordinary["symbols"]);
    let text = reply["ir"].as_array().unwrap();
    assert_eq!(text.len(), 1);
    let function = text[0].as_str().unwrap();
    let (body, _) = function.split_once("return ").unwrap();
    assert!(body.contains("iadd "));
    assert_eq!(fs::read(inspected).unwrap(), fs::read(dir.path().join("out.o")).unwrap());
}

#[test]
fn inspection_cannot_bypass_validation() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["exit"] = json!({"return":[9]});
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("invalid.json");
    fs::write(&input, serde_json::to_vec(&batch).unwrap()).unwrap();
    let file = dir.path().join("out.o");
    let output = Command::new(env!("CARGO_BIN_EXE_fai-clif-adapter"))
        .arg("--inspect-ir")
        .arg(input)
        .arg(&file)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(reply.get("ir").is_none() && !file.exists());
}

fn word_op(op: Value) -> Value {
    let mut batch = sample();
    batch["functions"][0]["slots"] = json!([16]);
    batch["functions"][0]["blocks"][0]["ops"] = json!([op]);
    batch["functions"][0]["blocks"][0]["exit"] = json!({"return":[0]});
    batch
}

#[test]
fn immediate_and_select_can_write_the_last_full_slot() {
    let mut batch = word_op(json!({"imm":["eq",0,0]}));
    batch["functions"][0]["blocks"][0]["ops"] = json!([
        {"imm":["eq",0,0]}, {"imm":["shl",0,63]}, {"select":[1,0,2]},
        {"stackStore":[3,0,8]}, {"stack":0}, {"load":["i64",4,8]}
    ]);
    batch["functions"][0]["blocks"][0]["exit"] = json!({"return":[5]});
    compile(batch);
}

#[test]
fn rejects_out_of_range_shift_immediate() {
    reject(word_op(json!({"imm":["shr",0,64]})), "shift amount");
}

#[test]
fn rejects_negative_shift_immediate() {
    reject(word_op(json!({"imm":["ushr",0,-1]})), "shift amount");
}

#[test]
fn rejects_non_predicate_select() {
    reject(word_op(json!({"select":[0,0,0]})), "expected I8");
}

#[test]
fn rejects_non_word_alternative() {
    let mut batch = word_op(json!({"select":[0,0,0]}));
    batch["functions"][0]["blocks"][0]["ops"] = json!([{"imm":["eq",0,0]}, {"select":[1,1,0]}]);
    reject(batch, "expected I64");
}

#[test]
fn rejects_missing_stack_store_slot() {
    reject(word_op(json!({"stackStore":[0,1,0]})), "undefined stack slot");
}

#[test]
fn rejects_negative_stack_store_offset() {
    reject(word_op(json!({"stackStore":[0,0,-8]})), "aligned slot range");
}

#[test]
fn rejects_misaligned_stack_store() {
    reject(word_op(json!({"stackStore":[0,0,1]})), "aligned slot range");
}

#[test]
fn rejects_truncated_stack_store() {
    let mut batch = word_op(json!({"stackStore":[0,0,8]}));
    batch["functions"][0]["slots"] = json!([15]);
    reject(batch, "aligned slot range");
}

#[test]
fn rejects_partial_word_stack_store() {
    let mut batch = word_op(json!({"stackStore":[0,0,0]}));
    batch["functions"][0]["blocks"][0]["ops"] = json!([{"imm":["eq",0,0]}, {"stackStore":[1,0,0]}]);
    reject(batch, "full word");
}

#[test]
fn checked_add_defines_a_word_and_a_following_predicate() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["ops"] = json!([{"addOverflow":[0,0]}, {"select":[2,0,1]}]);
    batch["functions"][0]["blocks"][0]["exit"] = json!({"return":[3]});
    compile(batch);
}

#[test]
fn checked_add_rejects_a_float_operand() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["ops"] = json!([{"const":["f64",0]}, {"addOverflow":[0,1]}]);
    reject(batch, "expected I64");
}

#[test]
fn a_cold_path_receives_the_checked_subtraction_word() {
    let mut batch = sample();
    batch["functions"][0]["blocks"] = json!([
        {"params":["i64"], "ops":[{"subOverflow":[0,0]}],
         "exit":{"branch":[2,[1,[0]],[2,[1]]]}},
        {"params":["i64"], "ops":["cold"], "exit":{"return":[0]}},
        {"params":["i64"], "ops":[], "exit":{"return":[0]}}
    ]);
    compile(batch);
}

#[test]
fn checked_subtraction_rejects_a_narrow_operand() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["ops"] = json!([{"const":["i16",1]}, {"subOverflow":[1,0]}]);
    reject(batch, "expected I64");
}

#[test]
fn cold_entry_is_rejected() {
    reject(word_op(json!("cold")), "cold marker");
}

#[test]
fn a_late_cold_marker_is_rejected() {
    let mut batch = sample();
    batch["functions"][0]["blocks"] = json!([
        {"params":["i64"], "ops":[], "exit":{"jump":[1,[0]]}},
        {"params":["i64"], "ops":[{"const":["i64",1]}, "cold"], "exit":{"return":[1]}}
    ]);
    let fault = reject(batch, "cold marker");
    assert_eq!(fault["block"], 1);
    assert_eq!(fault["operation"], 1);
}

#[test]
fn in_bounds_halfword_stores_keep_their_width() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["ops"] = json!([
        {"const":["i16",-32768]}, {"storeInBounds":[1,0,32]},
        {"load":["i16",0,32]}, {"const":["i16",32767]},
        {"bin":["eq",2,3]}, {"extendByte":4}
    ]);
    batch["functions"][0]["blocks"][0]["exit"] = json!({"return":[5]});
    compile(batch);
}

#[test]
fn a_halfword_cannot_be_used_as_a_store_address() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["ops"] = json!([
        {"const":["i16",-1]}, {"storeInBounds":[0,1,0]}
    ]);
    reject(batch, "expected I64");
}

#[test]
fn positive_halfword_overflow_is_rejected() {
    reject(word_op(json!({"const":["i16",32768]})), "out of range");
}

#[test]
fn negative_halfword_overflow_is_rejected() {
    reject(word_op(json!({"const":["i16",-32769]})), "out of range");
}

#[test]
fn unsigned_check_and_byte_load_use_word_operands() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["ops"] = json!([
        {"readonly":[0,24]}, {"const":["i64",0]}, {"bin":["ult",2,1]},
        {"loadByte":[0,32]}, {"select":[3,4,2]}
    ]);
    batch["functions"][0]["blocks"][0]["exit"] = json!({"return":[5]});
    compile(batch);
}

#[test]
fn byte_load_rejects_a_predicate_address() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["ops"] = json!([{"bin":["ult",0,0]}, {"loadByte":[1,32]}]);
    reject(batch, "expected I64");
}

#[test]
fn readonly_load_rejects_a_float_address() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["ops"] = json!([{"const":["f64",0]}, {"readonly":[1,24]}]);
    reject(batch, "expected I64");
}

#[test]
fn rejects_the_wrong_native_relocation_model() {
    let mut batch = sample();
    batch["settings"]["pic"] = json!(!batch["settings"]["pic"].as_bool().unwrap());
    reject(batch, "code generation settings");
}

#[test]
fn explicit_private_signature_returns_eight_components() {
    let mut batch = sample();
    let sig = &mut batch["functions"][0]["signature"];
    sig["tail"] = json!(true);
    sig["returns"] = json!(vec!["f64"; 8]);
    let body = &mut batch["functions"][0]["blocks"][0];
    body["ops"] = json!([{"bitcast":["f64",0]}]);
    body["exit"] = json!({"return":vec![1; 8]});
    compile(batch);
}

#[test]
fn private_signature_rejects_too_many_results() {
    let mut batch = sample();
    batch["functions"][0]["signature"]["tail"] = json!(true);
    batch["functions"][0]["signature"]["returns"] = json!(vec!["f64"; 9]);
    reject(batch, "eight f64");
}

#[test]
fn private_signature_rejects_an_ordinary_integer_result() {
    let mut batch = sample();
    batch["functions"][0]["signature"]["tail"] = json!(true);
    reject(batch, "eight i64");
}

#[test]
fn private_signature_rejects_mixed_register_classes() {
    let mut batch = sample();
    let sig = &mut batch["functions"][0]["signature"];
    sig["tail"] = json!(true);
    sig["returns"] = json!(["i64", "f64", "i64"]);
    reject(batch, "private return convention");
}

#[test]
fn private_signature_rejects_nine_integer_results() {
    let mut batch = sample();
    let sig = &mut batch["functions"][0]["signature"];
    sig["tail"] = json!(true);
    sig["returns"] = json!(vec!["i64"; 9]);
    reject(batch, "eight i64");
}

#[test]
fn private_signature_rejects_a_missing_result() {
    let mut batch = sample();
    let sig = &mut batch["functions"][0]["signature"];
    sig["tail"] = json!(true);
    sig["returns"] = json!([]);
    reject(batch, "private return convention");
}

#[test]
fn direct_signature_returns_seven_payload_words_and_a_tag() {
    let mut batch = sample();
    let producer = &mut batch["functions"][0];
    producer["signature"]["tail"] = json!(cfg!(target_arch = "x86_64"));
    producer["signature"]["returns"] = json!(vec!["i64"; 8]);
    producer["blocks"][0]["exit"] = json!({"return":[0, 1, 2, 0, 1, 2, 0, 1]});
    let caller = json!({
        "signature": {"name":"consume", "params":["i64"], "returns":["i64"]},
        "export": true, "slots": [],
        "blocks": [{"params":["i64"],"ops":[{"call":["answer",[0]]},{"bin":["add",1,8]}],
            "exit":{"return":[9]}}]
    });
    batch["functions"].as_array_mut().unwrap().push(caller);
    compile(batch);
}

#[test]
#[cfg(target_arch = "x86_64")]
fn wide_x64_results_require_an_explicit_private_signature() {
    let mut batch = sample();
    batch["functions"][0]["signature"]["returns"] = json!(vec!["f64"; 3]);
    reject(batch, "host register limit");
}

#[test]
#[cfg(target_arch = "aarch64")]
fn wide_arm64_integer_results_reject_the_private_signature() {
    let mut batch = sample();
    let sig = &mut batch["functions"][0]["signature"];
    sig["tail"] = json!(true);
    sig["returns"] = json!(vec!["i64"; 7]);
    reject(batch, "six integer return registers");
}

#[test]
fn two_owned_words_use_the_explicit_convention_only_on_windows_x64() {
    let mut batch = sample();
    let function = &mut batch["functions"][0];
    function["signature"]["returns"] = json!(["i64", "i64"]);
    function["signature"]["tail"] = json!(cfg!(all(target_arch = "x86_64", target_os = "windows")));
    function["blocks"][0]["exit"] = json!({"return":[0,2]});
    compile(batch);
}

#[test]
fn rejects_a_different_supported_native_architecture() {
    let mut batch = sample();
    batch["target"] = json!(if cfg!(target_arch = "x86_64") {
        "aarch64-unknown-linux-gnu"
    } else {
        "x86_64-unknown-linux-gnu"
    });
    reject(batch, "unsupported adapter version or target");
}

#[test]
fn scalar_conversions_preserve_the_declared_block_types() {
    let mut batch = sample();
    let body = &mut batch["functions"][0]["blocks"][0];
    body["ops"] = json!([
        {"signedToFloat":0}, {"squareRoot":1}, {"truncateSigned":2},
        {"const":["i8",-1]}, {"extendByte":4}, {"bin":["add",3,5]}
    ]);
    body["exit"] = json!({"return":[6]});
    compile(batch);
}

#[test]
fn rejects_extension_of_a_word_as_a_byte() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["ops"] = json!([{"extendByte":0}]);
    reject(batch, "expected I8");
}

#[test]
fn rejects_square_root_of_an_integer() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["ops"] = json!([{"squareRoot":0}]);
    reject(batch, "expected F64");
}

#[test]
fn atomic_word_load_takes_a_pointer() {
    let mut batch = sample();
    let body = &mut batch["functions"][0]["blocks"][0];
    body["ops"] = json!([{"atomicLoad":0}]);
    body["exit"] = json!({"return":[1]});
    compile(batch);
}

#[test]
fn rejects_atomic_load_from_a_byte() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["ops"] = json!([{"const":["i8",1]},{"atomicLoad":1}]);
    reject(batch, "expected I64");
}

#[test]
fn parallel_inputs_and_outputs_must_be_disjoint() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_fai-clif-adapter"))
        .current_dir(dir.path())
        .args(["--many", "first", "second", "second", "third"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["error"]["message"], "conflicting batch paths");
}

#[test]
fn emits_a_deterministic_host_object() {
    let bytes = compile(sample());
    assert_eq!(bytes, compile(sample()));
    let file = object::File::parse(bytes.as_slice()).unwrap();
    let format = if cfg!(target_os = "windows") {
        object::BinaryFormat::Coff
    } else if cfg!(target_vendor = "apple") {
        object::BinaryFormat::MachO
    } else {
        object::BinaryFormat::Elf
    };
    let arch = if cfg!(target_arch = "aarch64") {
        object::Architecture::Aarch64
    } else {
        object::Architecture::X86_64
    };
    assert_eq!(file.format(), format);
    assert_eq!(file.architecture(), arch);
    let name = if cfg!(target_vendor = "apple") { "_answer" } else { "answer" };
    assert!(file.symbol_by_name(name).unwrap().is_definition());
}

#[test]
fn multiple_requests_preserve_order_and_independent_object_identity() {
    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_fai-clif-adapter"));
    command.current_dir(dir.path()).arg("--many");
    let a = sample();
    let mut b = sample();
    b["functions"][0]["signature"]["name"] = json!("other");
    fs::write(dir.path().join("a.json"), a.to_string()).unwrap();
    fs::write(dir.path().join("b.json"), b.to_string()).unwrap();
    let result = command.args(["b.json", "b.o", "a.json", "a.o"]).output().unwrap();
    assert!(result.status.success());
    let replies: Vec<Value> = serde_json::Deserializer::from_slice(&result.stdout)
        .into_iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["symbols"], json!(["other"]));
    assert_eq!(replies[1]["symbols"], json!(["answer"]));
    assert_eq!(fs::read(dir.path().join("a.o")).unwrap(), compile(a));
    assert_eq!(
        replies[0]["readAndValidateNs"].as_u64().unwrap(),
        replies[0]["readNs"].as_u64().unwrap() + replies[0]["validateNs"].as_u64().unwrap()
    );
}

#[test]
fn failure_in_a_later_request_never_reports_partial_success() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.json"), sample().to_string()).unwrap();
    fs::write(dir.path().join("bad.json"), b"{").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_fai-clif-adapter"))
        .current_dir(dir.path())
        .args(["--many", "a.json", "a.o", "bad.json", "bad.o"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    let failure: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(failure["ok"], false);
    assert!(failure["error"]["message"].as_str().unwrap().starts_with("batch 1:"));
    assert!(!dir.path().join("bad.o").exists());
}

#[test]
fn unpaired_paths_are_rejected_before_emission() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.json"), sample().to_string()).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_fai-clif-adapter"))
        .current_dir(dir.path())
        .args(["--many", "a.json", "a.o", "a.json"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(!dir.path().join("a.o").exists());
}

#[test]
fn empty_group_is_rejected() {
    let result =
        Command::new(env!("CARGO_BIN_EXE_fai-clif-adapter")).arg("--many").output().unwrap();
    assert!(!result.status.success());
    let failure: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert!(failure["error"]["message"].as_str().unwrap().contains("1 to 32"));
}

#[test]
fn oversized_group_is_rejected_before_reading_inputs() {
    let result = Command::new(env!("CARGO_BIN_EXE_fai-clif-adapter"))
        .arg("--many")
        .args(std::iter::repeat_n(["missing.json", "unused.o"], 33).flatten())
        .output()
        .unwrap();
    assert!(!result.status.success());
    let failure: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert!(failure["error"]["message"].as_str().unwrap().contains("1 to 32"));
}

#[test]
fn supports_block_arguments_stack_and_indirect_calls() {
    let mut batch = sample();
    batch["functions"][0]["slots"] = json!([8]);
    batch["functions"][0]["blocks"] = json!([
        {"params":["i64"], "ops":[{"stack":0}, {"store":[0,1,0]}, {"load":["i64",1,0]},
            {"const":["i64",0]},{"bin":["gt",2,3]}], "exit":{"branch":[4,[1,[2]],[2,[3]]]}},
        {"params":["i64"], "ops":[{"const":["i64",1]}, {"bin":["sub",0,1]},
            {"address":"answer"}, {"indirect":[3,["i64"],["i64"],[2]]}], "exit":{"jump":[2,[4]]}},
        {"params":["i64"], "ops":[], "exit":{"return":[0]}}
    ]);
    compile(batch);
}

#[test]
fn data_relocates_functions_and_imports() {
    let mut batch = sample();
    batch["dataImports"] = json!(["external"]);
    batch["data"] = json!([{"name":"pair","export":true,"writable":true,"align":8,
        "bytes":vec![0u8;16],"relocations":[[0,"answer"],[8,"external"]]}]);
    let bytes = compile(batch);
    let file = object::File::parse(bytes.as_slice()).unwrap();
    assert_eq!(file.sections().map(|s| s.relocations().count()).sum::<usize>(), 2);
}

#[test]
fn checks_incompatible_version() {
    let mut batch = sample();
    batch["version"] = json!(0);
    reject(batch, "version");
}

#[test]
fn checks_target_before_emission() {
    let mut batch = sample();
    batch["target"] = json!("other");
    reject(batch, "target");
}

#[test]
fn rejects_undeclared_values_with_location() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["ops"][1] = json!({"bin":["add",0,2]});
    let fault = reject(batch, "undefined value");
    assert_eq!(fault["function"], "answer");
    assert_eq!(fault["block"], 0);
    assert_eq!(fault["operation"], 1);
}

#[test]
fn rejects_missing_blocks() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["exit"] = json!({"jump":[1,[]]});
    assert_eq!(reject(batch, "undefined block")["operation"], 2);
}

#[test]
fn rejects_wrong_edge_arity() {
    let mut batch = sample();
    batch["functions"][0]["blocks"] = json!([
        {"params":["i64"],"ops":[],"exit":{"jump":[1,[]]}},
        {"params":["i64"],"ops":[],"exit":{"return":[0]}}
    ]);
    reject(batch, "expected 1 arguments");
}

#[test]
fn rejects_wrong_call_signature() {
    let mut batch = sample();
    batch["imports"] = json!([{"name":"other","params":["f64"],"returns":["i64"]}]);
    batch["functions"][0]["blocks"][0]["ops"][1] = json!({"call":["other",[0]]});
    reject(batch, "expected F64");
}

#[test]
fn rejects_duplicate_symbols_across_kinds() {
    let mut batch = sample();
    batch["dataImports"] = json!(["answer"]);
    reject(batch, "duplicate");
}

#[test]
fn rejects_unknown_symbols() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["ops"][1] = json!({"address":"unknown"});
    reject(batch, "undefined symbol");
}

#[test]
fn rejects_invalid_relocation_offset() {
    let mut batch = sample();
    batch["data"] = json!([{"name":"x","export":true,"writable":false,"align":8,
        "bytes":[0],"relocations":[[0,"answer"]]}]);
    reject(batch, "relocation");
}

#[test]
fn rejects_missing_stack_slot() {
    let mut batch = sample();
    batch["functions"][0]["blocks"][0]["ops"][0] = json!({"stack":0});
    reject(batch, "stack slot");
}

#[test]
fn rejects_malformed_input_without_an_object() {
    let dir = tempfile::tempdir().unwrap();
    run(dir.path(), b"{", false);
    assert!(!dir.path().join("out.o").exists());
}

#[test]
fn preserves_existing_output() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("out.o");
    fs::write(&output, b"keep").unwrap();
    run(dir.path(), &serde_json::to_vec(&sample()).unwrap(), false);
    assert_eq!(fs::read(output).unwrap(), b"keep");
}
