//! Forced values run in operand order, including function-valued initializers.

use fai_db::{Db, FaiDatabase, SourceFile};
use fai_runtime as rt;
use fai_syntax::Symbol;

const HELPERS: &str = r#"module Other

public announce : Console -> String -> String / { Console }
let announce c value =
  let printed = c.writeLine value
  value

public pair : String -> String -> String
let pair first second = first ++ second

public read : String -> String -> String
let read first second = if String.length first = 0 then first else second

public readTuple : String * String -> String
let readTuple tuple =
  let (x, y) = tuple
  x ++ y
"#;

const READER: &str = r#"module Main

let first = Other.announce stdConsole "A"
let second = Other.announce stdConsole "B"
let callback =
  let label = Other.announce stdConsole "F"
  fun s -> label ++ s

public main : Runtime -> Unit / { Console }
let main rt =
  let c = rt.console
  let a = c.writeLine (Other.pair first (Other.announce c "1"))
  let b = c.writeLine (Other.read first (Other.announce c "2"))
  let d = c.writeLine (Other.readTuple (first, Other.announce c "3"))
  let e = c.writeLine (callback (Other.announce c "4"))
  let f = c.writeLine (first ++ Other.announce c "5")
  let local = callback
  let g = c.writeLine (local "6" ++ local "7")
  let unused = callback
  c.writeLine (Other.pair first second)
"#;

const OUTPUT: &str = "A\n1\nA1\nA\n2\n2\nA\n3\nA3\nF\n4\nF4\nA\n5\nA5\nF\nF6F7\nF\nA\nB\nAB\n";

fn program() -> (FaiDatabase, SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    db.add_source("Other.fai".into(), HELPERS.into());
    let id = db.add_source("Main.fai".into(), READER.into());
    let file = db.source_file(id).unwrap();
    (db, file)
}

#[test]
fn a_worker_sequences_values_before_nested_calls() {
    let (db, file) = program();
    let result = fai_driver::build_run_bundle(&db, file);
    assert!(result.bundle.is_some(), "{:?}", result.diagnostics);
    let bytes = serde_json::to_vec(&result.bundle.unwrap()).unwrap();
    let bundle = fai_driver::bundle_from_slice(&bytes).unwrap();
    let live = (rt::live_count(), rt::live_bytes());
    rt::capture_start();
    let status = fai_driver::jit_run_bundle(&bundle);
    assert_eq!((status, rt::capture_take()), (0, OUTPUT.into()));
    assert_eq!((rt::live_count(), rt::live_bytes()), live);
}

#[test]
fn native_code_evaluates_a_function_valued_initializer_once_at_the_binding() {
    let (db, file) = program();
    let output = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(output.path().join("order")).unwrap();
    let built = fai_driver::build_native(&db, file, &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let result = std::process::Command::new(built.artifact.unwrap()).output().unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(result.stdout, OUTPUT.as_bytes());
}

const FUNCTION: &str = "module Source\npublic id : String -> String\nlet id x = x\n";
const VALUE: &str = "module Source\npublic id : String -> String\nlet id = fun x -> x\n";
const CALLER: &str = "module Use\nlet run x =\n  let f = Source.id\n  (f x, f x)\n";

#[test]
fn a_changed_initializer_arity_invalidates_alias_propagation() {
    fai_tests::assert_incremental_with_std_matches_clean(
        &[
            &[("Source.fai", FUNCTION), ("Use.fai", CALLER)],
            &[("Source.fai", VALUE), ("Use.fai", CALLER)],
            &[("Source.fai", FUNCTION), ("Use.fai", CALLER)],
        ],
        |db, files| {
            let name = Symbol::intern("run");
            let caller = db.source_file(files[1]).unwrap();
            let source = db.source_file(files[0]).unwrap();
            let body = fai_core::pretty_def(&fai_core::core(db, caller, name));
            let count = if source.text(db).contains("fun x") { 1 } else { 2 };
            assert_eq!(body.matches("@id").count(), count, "{body}");
            (*fai_driver::object_code(db, caller, name, false)).clone()
        },
    );
}

#[test]
fn a_same_arity_body_edit_keeps_the_callers_native_object_cached() {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    db.add_source("Source.fai".into(), VALUE.into());
    let id = db.add_source("Use.fai".into(), CALLER.into());
    let file = db.source_file(id).unwrap();
    let before = fai_driver::object_code(&db, file, Symbol::intern("run"), false);
    db.enable_event_log();
    db.add_source("Source.fai".into(), VALUE.replace("-> x", "-> x ++ x"));
    let after = fai_driver::object_code(&db, file, Symbol::intern("run"), false);
    assert_eq!(before, after);
    assert!(!db.take_events().iter().any(|event| event.contains("object_code")));
}
