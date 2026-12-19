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
public type Packet 'a = | Empty | Triple 'a String Int
public triple : 'a -> String -> Int -> Packet 'a
let triple value label count = Triple value label count
public rotate : String * String * String -> String * String * String
let rotate t = match t with | (a, b, c) -> (c, a, b)
public type Row = { a : String, b : String, c : String, d : String }
public four : (Int -> String / 'e) -> Row / 'e
let four f = { a = f 1, b = f 2, c = f 3, d = f 4 }
public replace : Row -> String -> Row
let replace row text = { row with d = text }
public raw : Float -> String -> Int -> Char -> (Float * String * Int * Char)
let raw f s n c = (f, s, n, c)
"#;

const MAIN: &str = r#"module Main
let read box = match box with | Factory.Box x -> x
mark : Concurrency -> Clock -> Channel Int -> Int -> String / { Concurrency, Clock }
let mark c clock events n =
  let sent = c.send events n
  let delay = clock.sleep 1
  Int.toString n
checkWide : Concurrency -> Clock -> Bool / { Concurrency, Clock }
let checkWide c clock =
  let events = c.channel 4
  let row = Factory.four (mark c clock events)
  let order = [c.recv events, c.recv events, c.recv events, c.recv events]
  let nan = Float.fromBits 9221120237041090626
  let packet = Factory.triple nan row.d (-9223372036854775808)
  let (changed, shared) = Async.parallel2 c (fun _ -> Factory.replace row row.a) (fun _ -> packet)
  let ordered = order = [Some 1, Some 2, Some 3, Some 4]
  let unique = Factory.replace changed "new"
  let aliased = row.d = "4" && changed.d = "1" && unique = { a = "1", b = "2", c = "3", d = "new" }
  let rotated = Factory.rotate (row.a, row.b, row.a) = ("1", "1", "2")
  let (raw, text, count, letter) = Factory.raw nan row.c 9223372036854775807 'd'
  let scalar = Float.toBits raw = Float.toBits nan && text = "3" && count = 9223372036854775807 && letter = 'd'
  match shared with
  | Factory.Empty -> false
  | Factory.Triple f s n -> ordered && aliased && rotated && scalar && Float.toBits f = Float.toBits nan && s = "4" && n = -9223372036854775808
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
  let wider = checkWide c r.clock
  r.console.writeLine (if ordered && shared && changed && floats && values && wider then "ok" else "wrong")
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
fn a_generic_three_field_constructor_uses_uniform_words() {
    assert!(has_symbol(FACTORY, "triple", true, "fai_make_compact3"));
}

#[test]
fn rebuilding_a_triple_uses_the_available_argument_registers() {
    let symbol = if cfg!(all(target_arch = "x86_64", target_os = "windows")) {
        "fai_reuse"
    } else {
        "fai_reuse_compact3"
    };
    assert!(has_symbol(FACTORY, "rotate", true, symbol));
}

#[test]
fn constructing_a_four_field_record_uses_the_available_argument_registers() {
    let symbol = if cfg!(all(target_arch = "x86_64", target_os = "windows")) {
        "fai_make_data"
    } else {
        "fai_make_compact4"
    };
    assert!(has_symbol(FACTORY, "four", true, symbol));
}

#[test]
fn updating_a_four_field_record_uses_the_available_argument_registers() {
    let symbol = if cfg!(all(target_arch = "x86_64", target_os = "windows")) {
        "fai_reuse"
    } else {
        "fai_reuse_compact4"
    };
    assert!(has_symbol(FACTORY, "replace", true, symbol));
}

#[test]
fn a_four_field_value_with_raw_float_storage_keeps_its_descriptor() {
    assert!(has_symbol(FACTORY, "raw", true, "fai_make_data_scalar"));
}

#[test]
fn single_threaded_triples_keep_inline_allocation() {
    assert!(!has_symbol(FACTORY, "triple", false, "fai_make_compact3"));
}

#[test]
fn a_fifth_slot_keeps_the_general_constructor() {
    let source = "module Factory\npublic build : String -> String -> String -> String -> String -> String * String * String * String * String\nlet build a b c d e = (a, b, c, d, e)\n";
    assert!(has_symbol(source, "build", true, "fai_make_data"));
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
fn changing_a_four_field_layout_matches_clean_compilation() {
    let before = "module M\npublic row : String -> String -> String -> String -> String * String * String * String\nlet row a b c d = (a, b, c, d)\n";
    let after = before
        .replace("String -> String *", "Float -> String *")
        .replace("* String\n", "* Float\n");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", before)], &[("M.fai", &after)], &[("M.fai", before)]],
        |db, files| {
            (*fai_driver::object_code(
                db,
                db.source_file(files[0]).unwrap(),
                Symbol::intern("row"),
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
