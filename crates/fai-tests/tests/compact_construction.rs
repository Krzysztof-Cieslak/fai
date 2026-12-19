//! Small concurrent constructors pass owned fields directly to the runtime.

use fai_db::{Db, FaiDatabase};
use fai_syntax::Symbol;
use object::{Object, ObjectSymbol};

const FACTORY: &str = r#"module Factory
public type Box 'a = | Box 'a
public wrap : 'a -> Box 'a
let wrap x = Box x
public pair : String -> Bytes -> (String * Bytes)
let pair s bytes = (s, bytes)
public effectPair : (Int -> String / 'e) -> (String * Bytes) / 'e
let effectPair f = (f 1, Bytes.fromString (f 2))
public cons : 'a -> List 'a -> List 'a
let cons head tail = head :: tail
public mixed : Float -> String -> (Float * String)
let mixed f text = (f, text)
public swap : (String * String) -> (String * String)
let swap pair = match pair with | (x, y) -> (y, x)
public rewrap : Box String -> Box String
let rewrap value = match value with | Box s -> Box (s ++ "!")
public optional : String -> Option String
let optional s = Some s
"#;

const MAIN: &str = r#"module Main
let read box = match box with | Factory.Box x -> x
mark : Concurrency -> Clock -> Channel Int -> Int -> String / { Concurrency, Clock }
let mark c clock events n =
  let sent = c.send events n
  let delay = clock.sleep 1
  Int.toString n
public main : Runtime -> Unit / { Concurrency, Clock, Console }
let main r =
  let c = r.concurrency
  let events = c.channel 2
  let (a, b) = Factory.effectPair (mark c r.clock events)
  let first = c.recv events
  let second = c.recv events
  let original = (a, "second")
  let (swapped, boxed) = Async.parallel2 c (fun _ -> Factory.swap original) (fun _ -> Factory.wrap original)
  let ordered = first = Some 1 && second = Some 2 && a = "1" && Bytes.toString b = Some "2"
  let shared = swapped = ("second", "1") && read boxed = original && original = ("1", "second")
  let changed = read (Factory.rewrap (Factory.wrap a)) = "1!" && Factory.swap ("a", "b") = ("b", "a")
  let nan = Float.fromBits 9221120237041090626
  let (raw, text) = Factory.mixed nan a
  let floats = Float.toBits (read (Factory.wrap nan)) = Float.toBits raw && text = "1"
  let wide = read (Factory.wrap 9223372036854775807)
  let list = Factory.cons wide (Factory.cons (-9223372036854775808) [])
  let values = list = [9223372036854775807, -9223372036854775808] && Factory.optional a = Some "1"
  r.console.writeLine (if ordered && shared && changed && floats && values then "ok" else "wrong")
"#;

fn program() -> (FaiDatabase, fai_db::SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    db.add_source("Factory.fai".into(), FACTORY.into());
    let id = db.add_source("Main.fai".into(), MAIN.into());
    let file = db.source_file(id).unwrap();
    (db, file)
}

fn has_symbol(source: &str, name: &str, concurrent: bool, suffix: &str) -> bool {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Factory.fai".into(), source.into());
    let bytes =
        fai_driver::object_code(&db, db.source_file(id).unwrap(), Symbol::intern(name), concurrent);
    let file = object::File::parse(bytes.as_slice()).unwrap();
    file.symbols().any(|s| s.name().is_ok_and(|name| name.ends_with(suffix)))
}

#[test]
fn generic_wrapper_has_a_uniform_slot() {
    assert!(has_symbol(FACTORY, "wrap", true, "fai_make_compact1"));
}

#[test]
fn list_cells_use_the_two_field_entry() {
    assert!(has_symbol(FACTORY, "cons", true, "fai_make_compact2"));
}

#[test]
fn a_rebuilt_wrapper_passes_the_reuse_token_directly() {
    assert!(has_symbol(FACTORY, "rewrap", true, "fai_reuse_compact1"));
}

#[test]
fn a_rebuilt_tuple_passes_the_reuse_token_directly() {
    assert!(has_symbol(FACTORY, "swap", true, "fai_reuse_compact2"));
}

#[test]
fn a_float_slot_uses_the_scalar_descriptor() {
    assert!(has_symbol(FACTORY, "mixed", true, "fai_make_data_scalar"));
}

#[test]
fn a_wrapper_free_option_keeps_its_niche() {
    assert!(!has_symbol(FACTORY, "optional", true, "fai_make_compact1"));
}

#[test]
fn single_threaded_construction_retains_inline_allocation() {
    assert!(!has_symbol(FACTORY, "pair", false, "fai_make_compact2"));
}

#[test]
fn extended_tags_use_the_general_entry() {
    let mut source = String::from("module Factory\npublic type Wide =\n");
    for tag in 0..2048 {
        source.push_str(&format!("  | Tag{tag}\n"));
    }
    source.push_str("  | Last String\npublic build : String -> Wide\nlet build s = Last s\n");
    assert!(has_symbol(&source, "build", true, "fai_make_data"));
}

#[test]
fn worker_roundtrip_preserves_effect_order_and_value_representations() {
    let (db, file) = program();
    let bundle = fai_driver::build_run_bundle(&db, file);
    assert!(bundle.bundle.is_some(), "{:?}", bundle.diagnostics);
    let bytes = serde_json::to_vec(&bundle.bundle.unwrap()).unwrap();
    let bundle = fai_driver::bundle_from_slice(&bytes).unwrap();
    fai_runtime::capture_start();
    let code = fai_driver::jit_run_bundle(&bundle);
    let output = fai_runtime::capture_take();
    assert_eq!((code, output.as_str()), (0, "ok\n"));
}

#[test]
fn native_construction_survives_suspension_and_task_transfer() {
    let (db, file) = program();
    let dir = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(dir.path().join("compact")).unwrap();
    let built = fai_driver::build_native(&db, file, &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let output = std::process::Command::new(built.artifact.unwrap())
        .env("FAI_WORKERS", "2")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"ok\n");
}

#[test]
fn changing_a_uniform_slot_to_a_float_matches_clean_compilation() {
    let before =
        "module M\npublic pair : String -> Bytes -> (String * Bytes)\nlet pair a b = (a, b)\n";
    let after = before.replace("String", "Float");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", before)], &[("M.fai", &after)]],
        |db, files| {
            (*fai_driver::object_code(
                db,
                db.source_file(files[0]).unwrap(),
                Symbol::intern("pair"),
                true,
            ))
            .clone()
        },
    );
}

#[test]
fn a_comment_edit_preserves_the_constructor_object() {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Factory.fai".into(), FACTORY.into());
    let file = db.source_file(id).unwrap();
    let name = Symbol::intern("cons");
    let before = fai_driver::object_code(&db, file, name, true);
    db.add_source("Factory.fai".into(), format!("// shifted\n{FACTORY}"));
    let after = fai_driver::object_code(&db, file, name, true);
    assert!(std::sync::Arc::ptr_eq(&before, &after));
}
