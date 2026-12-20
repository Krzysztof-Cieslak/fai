//! Permanent list-backed tables retain field order, sharing and native relocations.

use std::sync::Mutex;

use fai_db::{Db, FaiDatabase, SourceFile, SourceOrigin};
use fai_runtime as rt;
use fai_syntax::Symbol;

static SERIAL: Mutex<()> = Mutex::new(());

const SOURCE: &str = r#"module Pairs
internal empty : Unit -> TextPairs.Table
let empty _ = TextPairs.fromList []
internal constant : Unit -> TextPairs.Table
let constant _ = TextPairs.fromList [("X", "one"), ("x", "雪"), ("", "")]
internal dynamic : String -> TextPairs.Table
let dynamic value = TextPairs.fromList [("X", value)]
internal choose : Bool -> String -> TextPairs.Table
let choose flag value = TextPairs.fromList (if flag then [("X", "plain")] else [("X", value)])

public main : Runtime -> Unit / { Console, Concurrency }
let main rt =
  let shared = constant ()
  let (first, second) = Async.parallel2 rt.concurrency
    (fun _ -> TextPairs.getAll "x" shared)
    (fun _ -> TextPairs.toList shared)
  let expected = [("X", "one"), ("x", "雪"), ("", "")]
  let indexed = TextPairs.fromRanges "Xonex雪" [| 0, 1, 1, 4, 4, 5, 5, 8, 8, 8, 8, 8 |]
  let same =
    match indexed with
    | Err _ -> false
    | Ok other -> other = shared && compare other shared = 0 && HashSet.size (HashSet.fromList [other, shared]) = 1
  let ok = first = ["one", "雪"] && second = expected && TextPairs.toList shared = expected && same
  rt.console.writeLine (if ok then "ok" else "wrong")
"#;

fn program() -> (FaiDatabase, SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source_with_origin(
        "<std>/Pairs.fai".into(),
        SOURCE.into(),
        SourceOrigin::StandardLibrary,
    );
    let file = db.source_file(id).unwrap();
    assert!(fai_tests::check_source_diagnostics(&db, file).is_empty());
    (db, file)
}

#[track_caller]
fn permanent(name: &str) {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut compiled = fai_driver::jit_compile(&db, file).unwrap();
    let make = compiled.function(Symbol::intern(name)).unwrap();
    let start = (rt::live_count(), rt::live_bytes());
    rt::reset_allocations();
    let a = rt::apply(make, &[rt::FAI_UNIT]);
    rt::fai_mark_shared(a);
    let b = rt::apply(make, &[rt::FAI_UNIT]);
    assert_eq!(rt::allocations(), 0);
    assert_eq!(a, b);
    assert_eq!(rt::fai_drop_reuse(a), 0, "permanent storage must never become a reuse token");
    rt::fai_drop(b);
    assert_eq!(start, (rt::live_count(), rt::live_bytes()));
}

#[test]
fn an_empty_table_needs_no_allocation() {
    permanent("empty");
}

#[test]
fn a_literal_table_and_its_children_survive_repeated_use() {
    permanent("constant");
}

#[test]
fn an_evaluated_pair_retains_the_original_string_until_the_table_dies() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut compiled = fai_driver::jit_compile(&db, file).unwrap();
    let make = compiled.function(Symbol::intern("dynamic")).unwrap();
    let start = (rt::live_count(), rt::live_bytes());
    let text = rt::make_str("live");
    let table = rt::apply(make, &[rt::fai_dup(text)]);
    rt::fai_drop(text);
    let result = rt::fai_text_pairs_get(table, rt::make_str("x"));
    let selected = rt::fai_data_field(result, 0);
    assert_eq!(rt::read_string(selected), b"live");
    rt::fai_drop(result);
    rt::fai_drop(selected);
    assert_eq!(start, (rt::live_count(), rt::live_bytes()));
}

#[test]
fn merging_a_computed_list_with_a_literal_keeps_the_runtime_value() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut compiled = fai_driver::jit_compile(&db, file).unwrap();
    let choose = compiled.function(Symbol::intern("choose")).unwrap();
    let start = (rt::live_count(), rt::live_bytes());
    let table = rt::apply(choose, &[rt::make_int(0), rt::make_str("dynamic")]);
    let result = rt::fai_text_pairs_get(table, rt::make_str("x"));
    let text = rt::fai_data_field(result, 0);
    assert_eq!(rt::read_string(text), b"dynamic");
    rt::fai_drop(text);
    rt::fai_drop(result);
    assert_eq!(start, (rt::live_count(), rt::live_bytes()));
}

#[test]
fn scheduled_worker_tables_agree_with_indexed_storage() {
    let (db, file) = program();
    let bundle = fai_driver::build_run_bundle(&db, file).bundle.unwrap();
    let bytes = serde_json::to_vec(&bundle).unwrap();
    let restored = fai_driver::bundle_from_slice(&bytes).unwrap();
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    rt::capture_start();
    let code = fai_driver::jit_run_bundle(&restored);
    assert_eq!((code, rt::capture_take()), (0, "ok\n".into()));
}

#[test]
fn native_relocations_retain_the_list_and_descriptor_on_two_workers() {
    let (db, file) = program();
    let dir = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(dir.path().join("tables")).unwrap();
    let built = fai_driver::build_native(&db, file, &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let result = std::process::Command::new(built.artifact.unwrap())
        .env("FAI_WORKERS", "2")
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(result.stdout, b"ok\n");
}
