//! Ownership of temporary arguments on calls returning multiple register values.

use std::sync::Mutex;

use fai_db::{Db, FaiDatabase, SourceFile};
use fai_runtime as rt;
use fai_syntax::Symbol;

static RUN: Mutex<()> = Mutex::new(());

const PRODUCER: &str = r#"module Producer
public type Options = { label : String, enabled : Bool }
public type Token = | Word Int | Empty

public options : Options
let options = { label = Int.toString 123, enabled = true }

public select : Options -> Int -> Result Token String
let select _ n = if n < 0 then Err "bad" else Ok (Word n)

public pair : Options -> Options -> String * String
let pair _ _ = ("x", "yz")

public floats : Options -> Float -> Float * Float
let floats _ x = (x, x + 1.0)

public ordered : String -> String -> Result Token String
let ordered left right =
  if String.length right = 1 then Err left else Ok Empty

public components : Float * Float -> String -> Result Token String
let components point text =
  let (x, y) = point
  if String.length text = 1 then Ok (Word (Float.toInt (x + y))) else Err "bad"

public edit : Array Int -> Array Int -> Result Int String
let edit target source =
  let edited = Array.push 29 target
  Ok (Array.length source * 10 + Array.length edited)

public inspect : Array Int -> Array Int -> Int
let inspect source target =
  let edited = Array.push 29 target
  Array.length source * 10 + Array.length edited
"#;

const READER: &str = r#"module Main
public read : Int -> Int
let read n =
  match Producer.select Producer.options n with
  | Ok (Producer.Word x) -> x
  | Err message -> String.length message
  | _ -> 0

public pair : Unit -> Int
let pair _ =
  let (a, b) = Producer.pair Producer.options Producer.options
  String.length a + String.length b

public floats : Int -> Int
let floats x =
  let (a, b) = Producer.floats Producer.options (Int.toFloat x)
  Float.toInt (a + b)

public consumeFirst : Int -> Int
let consumeFirst x =
  let xs = Array.push x (Array.withCapacity 3)
  match Producer.edit xs xs with
  | Ok total -> total
  | Err _ -> -1

public borrowFirst : Int -> Int
let borrowFirst x =
  let xs = Array.push x (Array.withCapacity 3)
  let alias = xs
  Producer.inspect alias xs

let first =
  let logged = stdConsole.writeLine "first"
  Int.toString 123

let second =
  let logged = stdConsole.writeLine "second"
  Int.toString 4

let coordinate =
  let logged = stdConsole.writeLine "coordinate"
  3.0

public main : Runtime -> Unit / { Console, Concurrency }
let main rt =
  let result = Producer.ordered first second
  let point = Producer.components (coordinate, 5.0) second
  let (a, b) = Async.parallel2 rt.concurrency (fun _ -> read 42) (fun _ -> read (-1))
  let valid = result = Err "123" && point = Ok (Producer.Word 8) && a = 42 && b = 3 && pair () = 3 && floats 4 = 9
  let original = consumeFirst 42 = 12 && borrowFirst 42 = 12
  rt.console.writeLine (if valid && original then "ok" else "wrong")
"#;

fn program() -> (FaiDatabase, SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    db.add_source("Producer.fai".into(), PRODUCER.into());
    let id = db.add_source("Main.fai".into(), READER.into());
    let file = db.source_file(id).unwrap();
    (db, file)
}

#[track_caller]
fn balanced(name: &str, input: i64, expected: i64) {
    let _guard = RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut image = fai_driver::jit_compile(&db, file).unwrap();
    let run = image.function(Symbol::intern(name)).unwrap();
    let baseline = (rt::live_count(), rt::live_bytes());
    let result = rt::apply(run, &[rt::make_int(input)]);
    assert_eq!(rt::read_int(result), expected);
    rt::fai_drop(result);
    assert_eq!((rt::live_count(), rt::live_bytes()), baseline);
}

#[test]
fn borrowed_initializer_is_released_on_a_success_return() {
    balanced("read", i64::MAX, i64::MAX);
}

#[test]
fn borrowed_initializer_is_released_on_an_error_return() {
    balanced("read", -1, 3);
}

#[test]
fn two_reads_of_one_initializer_have_independent_owners() {
    balanced("pair", 0, 3);
}

#[test]
fn scalar_component_returns_also_release_borrowed_temporaries() {
    balanced("floats", 4, 9);
}

#[test]
fn a_consumed_array_cannot_grow_a_later_borrowed_argument() {
    balanced("consumeFirst", 42, 12);
}

#[test]
fn a_borrowed_alias_stays_live_across_a_later_consuming_argument() {
    balanced("borrowFirst", 42, 12);
}

#[test]
fn the_array_controls_lend_one_parameter_and_consume_the_other() {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Producer.fai".into(), PRODUCER.into());
    let file = db.source_file(id).unwrap();
    let signature = |name| {
        let actual = fai_rc::borrow_signature(&db, file, Symbol::intern(name)).0;
        fai_test_cases::checked_value(&db, file, "borrow", name, actual)
    };
    assert_eq!(signature("edit"), [false, true]);
    assert_eq!(signature("inspect"), [true, false]);
}

#[test]
fn changing_the_parameter_ownership_matches_a_clean_native_caller() {
    let retained = PRODUCER.replace(
        "let select _ n = if n < 0 then Err \"bad\"",
        "let select settings n = if n < 0 then Err settings.label",
    );
    fai_tests::assert_incremental_with_std_matches_clean(
        &[
            &[("Producer.fai", PRODUCER), ("Main.fai", READER)],
            &[("Producer.fai", &retained), ("Main.fai", READER)],
            &[("Producer.fai", PRODUCER), ("Main.fai", READER)],
        ],
        |db, files| {
            let producer = db.source_file(files[0]).unwrap();
            let function = fai_rc::borrow_signature(db, producer, Symbol::intern("select"));
            assert_eq!(function.0[0], !producer.text(db).contains("settings.label"));
            let caller = db.source_file(files[1]).unwrap();
            (*fai_driver::object_code(db, caller, Symbol::intern("read"), true)).clone()
        },
    );
}

#[test]
fn a_worker_forces_the_owned_argument_before_the_borrowed_one() {
    let (db, file) = program();
    let built = fai_driver::build_run_bundle(&db, file);
    assert!(built.bundle.is_some(), "{:?}", built.diagnostics);
    let bytes = serde_json::to_vec(&built.bundle.unwrap()).unwrap();
    let bundle = fai_driver::bundle_from_slice(&bytes).unwrap();
    let _guard = RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    rt::capture_start();
    let code = fai_driver::jit_run_bundle(&bundle);
    assert_eq!((code, rt::capture_take()), (0, "first\nsecond\ncoordinate\nsecond\nok\n".into()));
}

#[test]
fn native_calls_release_temporaries_after_returning_all_components() {
    let (db, file) = program();
    let dir = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(dir.path().join("borrowed")).unwrap();
    let built = fai_driver::build_native(&db, file, &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let output = std::process::Command::new(built.artifact.unwrap())
        .env("FAI_WORKERS", "2")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"first\nsecond\ncoordinate\nsecond\nok\n");
}
