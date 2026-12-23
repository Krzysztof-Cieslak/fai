//! Exercise the isolated JIT boundary, including symbol and calling-convention checks.

use std::fs;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wait_timeout::ChildExt;

fn unit(cell: &str, arity: u64) -> Value {
    let words = [1_u64 << 38, 0, 48, 0, arity, 0];
    let bytes: Vec<_> = words.into_iter().flat_map(u64::to_le_bytes).collect();
    json!({
        "version":1, "target":target_lexicon::HOST.to_string(),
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
    worker(input, "--jit", &[])
}

#[track_caller]
fn worker(input: &Value, mode: &str, options: &[&str]) -> std::process::Output {
    let root = tempfile::tempdir().unwrap();
    worker_in(root.path(), input, mode, options)
}

#[track_caller]
fn worker_in(
    root: &std::path::Path,
    input: &Value,
    mode: &str,
    options: &[&str],
) -> std::process::Output {
    let file = root.join("image.json");
    fs::write(&file, input.to_string()).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_fai-clif-adapter"))
        .arg(mode)
        .arg(file)
        .args(options)
        .env("FAI_WORKERS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if child.wait_timeout(Duration::from_secs(30)).unwrap().is_none() {
        let _ = child.kill();
        let _ = child.wait();
        panic!("JIT worker did not terminate");
    }
    child.wait_with_output().unwrap()
}

fn arithmetic(operation: &str, second: i64) -> Value {
    let mut data = image();
    let entry = &mut data["units"][0];
    entry["imports"] = json!([
        {"name": operation, "params": ["i64", "i64"], "returns": ["i64"]},
        {"name":"fai_int_to_string","params":["i64"],"returns":["i64"]},
        {"name":"fai_console_write_line","params":["i64"],"returns":["i64"]}
    ]);
    entry["functions"][0]["blocks"][0] = json!({
        "params":["i64","i64"],
        "ops":[{"const":["i64",17]}, {"const":["i64",second * 2 + 1]},
               {"call":[operation,[2,3]]}, {"call":["fai_int_to_string",[4]]},
               {"call":["fai_console_write_line",[5]]}],
        "exit":{"return":[6]}
    });
    data
}

#[track_caller]
fn cached(root: &std::path::Path, input: &Value, expected: &[u8]) {
    let out = worker_in(root, input, "--jit-bounded", &["20000", "20000", "0", "--session-cache"]);
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    assert_eq!(out.stdout, expected);
    assert!(root.join("jit-functions.bin").is_file());
}

#[test]
fn consecutive_workers_relocate_cached_calls_in_the_current_module() {
    let dir = tempfile::tempdir().unwrap();
    cached(dir.path(), &arithmetic("fai_int_add", 2), b"10\n");
    let mut second = arithmetic("fai_int_sub", 2);
    second["units"].as_array_mut().unwrap().insert(0, unit("other", 0));
    cached(dir.path(), &second, b"6\n");
}

fn many_units() -> Value {
    let mut request = image();
    let units = request["units"].as_array_mut().unwrap();
    for i in 0..126 {
        units.push(unit(&format!("peer_{i}"), 0));
    }
    request
}

fn measured_imports(number: i64, field: i64) -> Value {
    let mut request = many_units();
    let units = request["units"].as_array_mut().unwrap();
    let data = &mut units[0];
    data["imports"] = json!([
        {"name":"number","params":[],"returns":["i64"]},
        {"name":"fai_int_add","params":["i64","i64"],"returns":["i64"]},
        {"name":"fai_int_to_string","params":["i64"],"returns":["i64"]},
        {"name":"fai_console_write_line","params":["i64"],"returns":["i64"]}
    ]);
    data["dataImports"] = json!(["FAI_CLOSURE_DESC", "field"]);
    data["functions"][0]["blocks"][0] = json!({
        "params":["i64","i64"],
        "ops":[{"call":["number",[]]}, {"address":"field"}, {"load":["i64",3,0]},
               {"call":["fai_int_add",[2,4]]},{"call":["fai_int_to_string",[5]]},
               {"call":["fai_console_write_line",[6]]}],
        "exit":{"return":[7]}
    });
    let last = units.last_mut().unwrap();
    last["data"].as_array_mut().unwrap().push(json!({
        "name":"field", "export":true, "writable":false, "align":8,
        "bytes":(field * 2 + 1).to_le_bytes(), "relocations":[]
    }));
    last["functions"].as_array_mut().unwrap().push(json!({
        "signature":{"name":"number","params":[],"returns":["i64"]},
        "export":true,"slots":[],"blocks":[{"params":[],"ops":[{"const":["i64",number * 2 + 1]}],
                                            "exit":{"return":[0]}}]
    }));
    request
}

fn stage_suite(dir: &std::path::Path, image: &Value) -> Value {
    let bytes = serde_json::to_vec(image).unwrap();
    fs::write(dir.join("jit-suite.json"), &bytes).unwrap();
    json!({"version":1,"image":format!("{:x}", Sha256::digest(bytes)),"arguments":[]})
}

fn shared(dir: &std::path::Path, job: &Value) -> std::process::Output {
    worker_in(
        dir,
        job,
        "--jit-bounded",
        &["20000", "20000", "0", "--shared-image", "--session-cache"],
    )
}

#[track_caller]
fn run_shared(dir: &std::path::Path, job: &Value, expected: &[u8]) {
    let result = shared(dir, job);
    assert!(result.status.success() && result.stderr.is_empty(), "{result:?}");
    assert_eq!(result.stdout, expected);
    assert!(dir.join("jit-image.bin").is_file());
}

#[track_caller]
fn reject_shared(dir: &std::path::Path, job: &Value, message: &str) {
    let result = shared(dir, job);
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(result.stdout.is_empty());
    let error: Value = serde_json::from_slice(&result.stderr).unwrap();
    assert!(error["error"]["message"].as_str().unwrap().contains(message), "{error}");
}

#[test]
fn shared_image_rebinds_private_code_imports_and_data_in_a_fresh_process() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let job = stage_suite(root, &measured_imports(40, 2));
    run_shared(root, &job, b"42\n");
    // A genuine image hit needs neither the input nor the individual functions.
    fs::remove_file(root.join("jit-suite.json")).unwrap();
    fs::remove_file(root.join("jit-functions.bin")).unwrap();
    run_shared(root, &job, b"42\n");
    assert!(!root.join("jit-functions.bin").exists());
}

#[test]
fn shared_image_uses_the_current_argument_list() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut request = image();
    let unit = &mut request["units"][0];
    unit["imports"] = json!([
        {"name":"fai_env_args","params":["i64"],"returns":["i64"]},
        {"name":"fai_data_field","params":["i64","i64"],"returns":["i64"]},
        {"name":"fai_drop","params":["i64"],"returns":[]},
        {"name":"fai_console_write_line","params":["i64"],"returns":["i64"]}
    ]);
    unit["functions"][0]["blocks"][0] = json!({
        "params":["i64","i64"],
        "ops":[{"const":["i64",1]},{"call":["fai_env_args",[2]]},{"const":["i64",0]},
               {"call":["fai_data_field",[3,4]]},{"call":["fai_drop",[3]]},
               {"call":["fai_console_write_line",[5]]}],
        "exit":{"return":[6]}
    });
    let mut job = stage_suite(root, &request);
    job["arguments"] = json!(["the first case"]);
    run_shared(root, &job, b"the first case\n");
    let original = fs::read(root.join("jit-image.bin")).unwrap();
    fs::remove_file(root.join("jit-suite.json")).unwrap();
    job["arguments"] = json!(["λ: another\ncase"]);
    run_shared(root, &job, "λ: another\ncase\n".as_bytes());
    assert_eq!(original, fs::read(root.join("jit-image.bin")).unwrap());
}

#[test]
fn replacing_a_shared_suite_and_restoring_it_uses_the_right_code() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let first = stage_suite(root, &measured_imports(40, 2));
    run_shared(root, &first, b"42\n");
    let second = stage_suite(root, &measured_imports(40, 3));
    run_shared(root, &second, b"43\n");
    let restored = stage_suite(root, &measured_imports(40, 2));
    assert_eq!(restored, first);
    run_shared(root, &restored, b"42\n");
}

#[test]
fn a_different_suite_cannot_replace_a_missing_image() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let job = stage_suite(root, &arithmetic("fai_int_add", 2));
    stage_suite(root, &arithmetic("fai_int_add", 3));
    reject_shared(root, &job, "changed test image");
    assert!(!root.join("jit-image.bin").exists());
}

#[test]
fn a_rejected_body_preserves_the_last_verified_image() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut image = measured_imports(40, 2);
    run_shared(root, &stage_suite(root, &image), b"42\n");
    let before = fs::read(root.join("jit-image.bin")).unwrap();
    image["units"][0]["functions"][0]["blocks"][0]["exit"] = json!({"return":[99]});
    reject_shared(root, &stage_suite(root, &image), "undefined value");
    assert_eq!(fs::read(root.join("jit-image.bin")).unwrap(), before);
}

#[test]
fn cached_units_still_check_the_new_links_between_declarations() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut image = measured_imports(40, 2);
    run_shared(root, &stage_suite(root, &image), b"42\n");
    let unit = &mut image["units"][127]["functions"][1];
    unit["signature"]["params"] = json!(["i64"]);
    unit["blocks"][0]["params"] = json!(["i64"]);
    reject_shared(root, &stage_suite(root, &image), "incompatible JIT import signature");
}

#[test]
fn a_different_import_linkage_can_reload_the_original_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut image = measured_imports(40, 2);
    run_shared(root, &stage_suite(root, &image), b"42\n");
    // The caller's instructions are identical. Its callee and data are now
    // final at the point where the caller is emitted, changing the code key.
    image["units"].as_array_mut().unwrap().rotate_right(1);
    run_shared(root, &stage_suite(root, &image), b"42\n");
}

#[test]
fn an_invalid_invocation_digest_cannot_use_a_warm_image() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut job = stage_suite(root, &image());
    run_shared(root, &job, b"");
    job["image"] = json!("G".repeat(64));
    reject_shared(root, &job, "invalid shared test invocation");
}

#[test]
fn a_changed_entry_must_revalidate_its_arity() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut program = many_units();
    run_shared(root, &stage_suite(root, &program), b"");
    program["entry"] = json!("runtime");
    program["builder"] = json!("entry");
    reject_shared(root, &stage_suite(root, &program), "invalid JIT entry closure");
}

#[test]
fn a_damaged_link_image_is_rebuilt_from_the_verified_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let job = stage_suite(root, &measured_imports(40, 2));
    run_shared(root, &job, b"42\n");
    let file = root.join("jit-image.bin");
    let original = fs::read(&file).unwrap();
    let mut broken = original.clone();
    broken[32] ^= 1;
    fs::write(&file, broken).unwrap();
    run_shared(root, &job, b"42\n");
    assert_eq!(fs::read(file).unwrap(), original);
}

#[test]
fn a_truncated_link_image_rebuilds_without_reusing_an_old_result() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let job = stage_suite(root, &arithmetic("fai_int_sub", 3));
    run_shared(root, &job, b"5\n");
    fs::write(root.join("jit-image.bin"), b"short").unwrap();
    run_shared(root, &job, b"5\n");
    fs::remove_file(root.join("jit-suite.json")).unwrap();
    run_shared(root, &job, b"5\n");
}

#[test]
fn a_saved_argument_vector_cannot_enter_a_shared_image() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = image();
    request["arguments"] = json!(["earlier"]);
    reject_shared(dir.path(), &stage_suite(dir.path(), &request), "no saved arguments");
}

#[test]
fn shared_invocations_require_the_explicit_cache_option() {
    let dir = tempfile::tempdir().unwrap();
    let job = stage_suite(dir.path(), &image());
    let result =
        worker_in(dir.path(), &job, "--jit-bounded", &["20000", "20000", "0", "--shared-image"]);
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("requires a private cache"));
}

#[test]
fn shared_invocations_reject_saved_external_libraries_before_loading_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = image();
    request["libraries"] = json!([dir.path().join("missing")]);
    reject_shared(dir.path(), &stage_suite(dir.path(), &request), "self-contained image");
}

#[test]
fn shared_workers_observe_the_current_deadline_even_on_a_cache_hit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut request = image();
    request["units"][0]["imports"] =
        json!([{"name":"fai_sleep","params":["i64"],"returns":["i64"]}]);
    request["units"][0]["functions"][0]["blocks"] = json!([{
        "params":["i64","i64"],"ops":[{"const":["i64",1001]},{"call":["fai_sleep",[2]]}],
        "exit":{"return":[3]}
    }]);
    let job = stage_suite(root, &request);
    run_shared(root, &job, b"");
    fs::remove_file(root.join("jit-suite.json")).unwrap();
    let result = worker_in(
        root,
        &job,
        "--jit-bounded",
        &["20000", "15", "10000", "--shared-image", "--session-cache"],
    );
    assert_eq!(result.status.code(), Some(124), "{result:?}");
}

#[test]
fn large_worker_rebinds_calls_and_data_after_module_ids_move() {
    let dir = tempfile::tempdir().unwrap();
    cached(dir.path(), &measured_imports(40, 2), b"42\n");
    let mut changed = measured_imports(-10, 3);
    changed["units"].as_array_mut().unwrap().insert(0, unit("preceding_unit", 0));
    cached(dir.path(), &changed, b"-7\n");
    cached(dir.path(), &measured_imports(40, 2), b"42\n");
}

#[test]
fn large_worker_checks_a_changed_block_before_reusing_code() {
    let dir = tempfile::tempdir().unwrap();
    let mut program = many_units();
    cached(dir.path(), &program, b"");
    let path = dir.path().join("jit-functions.bin");
    let stored = fs::read(&path).unwrap();
    program["units"][0]["functions"][0]["blocks"][0]["exit"] = json!({"return":[9]});
    let out = worker_in(dir.path(), &program, "--jit-pure", &["--session-cache"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("undefined value"));
    assert_eq!(fs::read(path).unwrap(), stored);
}

#[test]
fn changing_a_literal_recompiles_its_function() {
    let dir = tempfile::tempdir().unwrap();
    cached(dir.path(), &arithmetic("fai_int_sub", 1), b"7\n");
    cached(dir.path(), &arithmetic("fai_int_sub", 3), b"5\n");
    cached(dir.path(), &arithmetic("fai_int_sub", 1), b"7\n");
}

#[test]
fn a_torn_cache_is_replaced_after_linking() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jit-functions.bin");
    fs::write(&path, b"partial").unwrap();
    cached(dir.path(), &arithmetic("fai_int_add", 2), b"10\n");
    assert!(fs::metadata(path).unwrap().len() > 40);
}

#[test]
fn failed_validation_never_publishes_a_cache() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = arithmetic("fai_int_add", 1);
    request["units"][0]["functions"][0]["blocks"][0]["exit"] = json!({"return":[44]});
    let out = worker_in(dir.path(), &request, "--jit-pure", &["--session-cache"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("undefined value"));
    assert!(!dir.path().join("jit-functions.bin").exists());
}

#[test]
fn cache_hits_still_require_a_compatible_image() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = image();
    cached(dir.path(), &request, b"");
    let path = dir.path().join("jit-functions.bin");
    let before = fs::read(&path).unwrap();
    request["units"][1]["target"] = json!("unsupported");
    let out = worker_in(dir.path(), &request, "--jit-pure", &["--session-cache"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported adapter"));
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn pure_and_native_workers_resolve_libraries_independently() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = image();
    request["libraries"] = json!([dir.path().join("not-a-library")]);
    let discovery = worker_in(dir.path(), &request, "--jit-pure", &["--session-cache"]);
    assert!(discovery.status.success(), "{discovery:?}");
    let out = worker_in(dir.path(), &request, "--jit", &["--session-cache"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("could not load native library"));
}

#[test]
fn default_execution_writes_no_machine_code_cache() {
    let dir = tempfile::tempdir().unwrap();
    let out = worker_in(dir.path(), &image(), "--jit", &[]);
    assert!(out.status.success(), "{out:?}");
    assert!(!dir.path().join("jit-functions.bin").exists());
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
fn private_symbols_and_imports_survive_multiple_compilation_groups() {
    let mut program = image();
    let batches = program["units"].as_array_mut().unwrap();
    for i in 0..260 {
        batches.push(unit(&format!("private_cell_{i}"), 0));
    }
    let last = batches.last_mut().unwrap();
    last["functions"][0]["export"] = json!(true);
    last["functions"][0]["signature"]["name"] = json!("finish");
    last["data"][0]["relocations"][1][1] = json!("finish");
    batches[0]["imports"] = json!([{"name":"finish","params":["i64","i64"],"returns":["i64"]}]);
    batches[0]["functions"][0]["blocks"][0]["ops"] = json!([{"call":["finish",[0,1]]}]);
    let output = invoke(&program);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
}

#[test]
fn scheduled_entry_uses_a_fresh_runtime() {
    let mut program = image();
    program["concurrent"] = json!(true);
    let output = invoke(&program);
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn pure_preparation_never_loads_a_native_library() {
    let dir = tempfile::tempdir().unwrap();
    let mut program = image();
    program["libraries"] = json!([dir.path().join("unused-native-library")]);
    program["units"][0]["imports"] = json!([{"name":"unused_native","params":[],"returns":[]}]);
    let output = worker(&program, "--jit-pure", &[]);
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn bounded_entry_completes_with_no_cleanup_grace() {
    let output = worker(&image(), "--jit-bounded", &["20000", "20000", "0"]);
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn bounded_entry_rejects_a_zero_execution_deadline() {
    let output = worker(&image(), "--jit-bounded", &["20000", "0", "1000"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("invalid JIT deadline"));
}

#[test]
fn bounded_entry_retains_preparation_errors() {
    let mut program = image();
    program["builder"] = json!("unknown");
    let output = worker(&program, "--jit-bounded", &["20000", "1", "0"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing JIT entry"));
}

#[test]
fn bounded_entry_cancels_a_parked_root_before_the_hard_stop() {
    let mut program = image();
    let unit = &mut program["units"][0];
    unit["imports"] = json!([{"name":"fai_sleep","params":["i64"],"returns":["i64"]}]);
    unit["functions"][0]["blocks"] = json!([{
        "params":["i64","i64"],
        "ops":[{"const":["i64",120001]},{"call":["fai_sleep",[2]]}],
        "exit":{"return":[3]}
    }]);
    let output = worker(&program, "--jit-bounded", &["20000", "20", "10000"]);
    assert_eq!(output.status.code(), Some(124), "{output:?}");
}

#[test]
fn a_noncooperative_loop_stops_after_cleanup_grace() {
    let mut program = image();
    program["units"][0]["functions"][0]["blocks"] = json!([
        {"params":["i64","i64"],"ops":[],"exit":{"jump":[1,[]]}},
        {"params":[],"ops":[],"exit":{"jump":[1,[]]}}
    ]);
    let output = worker(&program, "--jit-bounded", &["20000", "20", "10"]);
    assert_eq!(output.status.code(), Some(125), "{output:?}");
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

fn wide_signature() -> Value {
    json!({"name":"digits","params":[],"returns":vec!["i64"; 8],"tail":cfg!(target_arch = "x86_64")})
}

#[test]
fn a_wide_direct_call_needs_a_definition_in_the_image() {
    let mut program = image();
    program["units"][0]["imports"] = json!([wide_signature()]);
    reject(&program, "missing JIT definition for wide or private call");
}

#[test]
fn a_cross_unit_call_preserves_all_eight_integer_results_in_order() {
    let mut program = image();
    let constants: Vec<_> = (1..=8).map(|n| json!({"const":["i64",n]})).collect();
    let producer = json!({
        "signature":wide_signature(), "slots":[], "export":true,
        "blocks":[{"params":[],"ops":constants,"exit":{"return":[0,1,2,3,4,5,6,7]}}]
    });
    program["units"][1]["functions"].as_array_mut().unwrap().push(producer);
    program["units"][0]["imports"] = json!([wide_signature()]);
    // The two uniform arguments are followed by results 2..9. Shift in
    // each digit so that even a permutation changes the expected word.
    let mut ops = vec![json!({"call":["digits",[]]})];
    let mut prefix = 2;
    let mut next = 10;
    for digit in 3..10 {
        ops.push(json!({"imm":["shl",prefix,4]}));
        ops.push(json!({"bin":["or",next,digit]}));
        prefix = next + 1;
        next += 2;
    }
    ops.push(json!({"imm":["eq",prefix,0x1234_5678]}));
    program["units"][0]["functions"][0]["blocks"] = json!([
        {"params":["i64","i64"],"ops":ops,"exit":{"branch":[next,[1,[]],[2,[]]]}},
        {"params":[],"ops":[{"const":["i64",1]}],"exit":{"return":[0]}},
        {"params":[],"ops":[],"exit":"trap"}
    ]);
    let result = invoke(&program);
    assert!(result.status.success(), "{result:?}");
    assert!(result.stdout.is_empty() && result.stderr.is_empty());
}

#[test]
fn duplicate_export_is_rejected() {
    let mut program = image();
    program["units"][1]["data"][0]["name"] = json!("entry");
    reject(&program, "conflicting JIT export");
}
