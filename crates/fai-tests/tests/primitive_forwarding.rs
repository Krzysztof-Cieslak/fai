//! Strict ordering, representation and incremental cutoffs through primitive re-exports.

use fai_db::{Db, FaiDatabase, SourceFile};
use fai_syntax::Symbol;

const ACCESS: &str = r#"module Access
public get : Int -> Array 'a -> 'a
let get index values = Array.unsafeGet index values

public apply : (Array 'a -> 'a) -> Array 'a -> 'a
let apply f values = f values
"#;

const APP: &str = r#"module Main
index : Console -> Int / { Console }
let index c =
  let printed = c.writeLine "index"
  1

values : Console -> Array Int / { Console }
let values c =
  let printed = c.writeLine "values"
  [| 18, 42 |]

public main : Runtime -> Unit / { Console }
let main rt =
  let n = Access.get (index rt.console) (values rt.console)
  let floats = [| Float.fromBits 0xfff8000000000032, -0.0 |]
  let a = Access.get 0 floats
  let b = Access.apply (Access.get 1) floats
  let headers = Headers.fromList [("X", "first"), ("x", "second")]
  let alias = Headers.toList headers
  let typed = Float.toBits a = 0xfff8000000000032 && Float.toBits b = 0x8000000000000000
  let retained = Headers.toList headers = alias && Headers.getAll "x" headers = ["first", "second"]
  rt.console.writeLine (if typed && retained then Int.toString n else "wrong")
"#;

fn program(caller: &str) -> (FaiDatabase, SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    db.add_source("Access.fai".into(), ACCESS.into());
    let id = db.add_source("Main.fai".into(), caller.into());
    let file = db.source_file(id).unwrap();
    (db, file)
}

#[test]
fn serialized_forwarders_evaluate_each_operand_once_in_source_order() {
    let (db, file) = program(APP);
    let result = fai_driver::build_run_bundle(&db, file);
    assert!(result.bundle.is_some(), "{:?}", result.diagnostics);
    let bytes = serde_json::to_vec(&result.bundle.unwrap()).unwrap();
    let bundle = fai_driver::bundle_from_slice(&bytes).unwrap();
    fai_runtime::capture_start();
    let code = fai_driver::jit_run_bundle(&bundle);
    assert_eq!((code, fai_runtime::capture_take()), (0, "index\nvalues\n42\n".into()));
}

#[test]
fn native_forwarders_keep_partial_calls_and_float_bits() {
    let (db, file) = program(APP);
    let out = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(out.path().join("forward")).unwrap();
    let built = fai_driver::build_native(&db, file, &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let run = std::process::Command::new(built.artifact.unwrap()).output().unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    assert_eq!(run.stdout, b"index\nvalues\n42\n");
}

const CALLER: &str = "module Main\nlet read i xs = Access.get i xs\n";

#[test]
fn adding_argument_work_invalidates_the_forwarder() {
    let changed = ACCESS.replace("unsafeGet index", "unsafeGet (index + 1)");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[
            &[("Access.fai", ACCESS), ("Main.fai", CALLER)],
            &[("Access.fai", &changed), ("Main.fai", CALLER)],
            &[("Access.fai", ACCESS), ("Main.fai", CALLER)],
        ],
        |db, ids| {
            let read = Symbol::intern("read");
            let file = db.source_file(ids[1]).unwrap();
            let core = fai_core::pretty_def(&fai_core::core_inlined(db, file, read));
            let modified = db.source_file(ids[0]).unwrap().text(db).contains("index + 1");
            assert_eq!(core.contains("@get"), modified, "{core}");
            (*fai_driver::object_code(db, file, read, false)).clone()
        },
    );
}

#[test]
fn renaming_a_forwarding_parameter_preserves_the_callers_object() {
    let (mut db, file) = program(CALLER);
    let name = Symbol::intern("read");
    let before = fai_driver::object_code(&db, file, name, false);
    db.enable_event_log();
    db.add_source("Access.fai".into(), ACCESS.replace("index", "position"));
    let after = fai_driver::object_code(&db, file, name, false);
    assert_eq!(before, after);
    assert!(!db.take_events().iter().any(|event| event.contains("object_code")));
}
