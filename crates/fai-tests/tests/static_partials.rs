//! Relocations, argument ownership and repeated use of partial applications.

use std::sync::Mutex;

use fai_db::{Db, FaiDatabase, SourceFile};
use fai_runtime as rt;
use fai_syntax::Symbol;

static RUN: Mutex<()> = Mutex::new(());

const SOURCE: &str = r#"module Main

let annotate label n items suffix =
  label ++ Int.toString (n + List.length items) ++ suffix

public fixed : Unit -> String -> String
let fixed _ = annotate "λ" 0x7fffffffffffffff [1, 2, 3]

let sum a b c = a + b + c
public extend : Unit -> Int -> Int -> Int
let extend _ = sum 7

let select a b = if b then sum a 1 else sum a 2
public selectLater : Unit -> Bool -> Int -> Int
let selectLater _ = select 40

let prefix label text = label ++ text
public choose : Bool -> String -> String -> String
let choose fixed label = prefix (if fixed then "first" else label)

let wide a b c d e f g h i j = a + b + c + d + e + f + g + h + i + j
public eight : Unit -> Int -> Int -> Int
let eight _ = wide 1 2 3 4 5 6 7 8

public nine : Unit -> Int -> Int
let nine _ = wide 1 2 3 4 5 6 7 8 9

let call f x = f x
public nested : Unit -> String -> String
let nested _ = call (prefix "from ")

public main : Runtime -> Unit / { Console, Concurrency }
let main r =
  let f = fixed ()
  let g = nested ()
  let (first, second) = Async.parallel2 r.concurrency (fun _ -> f "a") (fun _ -> f "b")
  let suffix = String.drop 1 (f "c")
  let ok = first = "λ-9223372036854775806a" && second = "λ-9223372036854775806b" && suffix = "-9223372036854775806c" && g "one" = "from one" && g "two" = "from two"
  r.console.writeLine (if ok then "ok" else "wrong")
"#;

fn program() -> (FaiDatabase, SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Main.fai".into(), SOURCE.into());
    let file = db.source_file(id).unwrap();
    assert!(fai_tests::check_source_diagnostics(&db, file).is_empty());
    (db, file)
}

#[track_caller]
fn check(name: &str, use_value: impl FnOnce(rt::Value)) {
    let _guard = RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut compiled = fai_driver::jit_compile(&db, file).unwrap();
    let constructor = compiled.function(Symbol::intern(name)).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    rt::reset_allocations();
    let value = rt::apply(constructor, &[rt::FAI_UNIT]);
    rt::fai_mark_shared(value);
    let again = rt::apply(constructor, &[rt::FAI_UNIT]);
    assert_eq!(rt::allocations(), 0);
    assert_eq!(value, again);
    rt::fai_drop(again);
    use_value(value);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn a_literal_prefix_keeps_a_wide_box_and_a_list_without_a_heap_cell() {
    check("fixed", |value| {
        let text = rt::apply(value, &[rt::make_str("!")]);
        assert_eq!(rt::read_string(text), "λ-9223372036854775806!".as_bytes());
        rt::fai_drop(text);
    });
}

#[test]
fn an_extended_prefix_preserves_its_first_argument() {
    check("extend", |value| {
        let extended = rt::apply(value, &[rt::make_int(15)]);
        assert_eq!(rt::read_int(rt::apply(extended, &[rt::make_int(20)])), 42);
    });
}

#[test]
fn over_application_applies_the_remaining_argument_to_the_returned_function() {
    check("selectLater", |value| {
        let result = rt::apply(value, &[rt::make_int(1), rt::make_int(1)]);
        assert_eq!(rt::read_int(result), 42);
    });
}

#[test]
fn an_immortal_partial_can_be_an_argument_of_another_partial() {
    check("nested", |value| {
        let text = rt::apply(value, &[rt::make_str("here")]);
        assert_eq!(rt::read_string(text), b"from here");
        rt::fai_drop(text);
    });
}

#[test]
fn eight_saved_arguments_and_two_more_pass_through_the_wide_call() {
    check("eight", |value| {
        assert_eq!(rt::read_int(rt::apply(value, &[rt::make_int(5), rt::make_int(1)])), 42);
    });
}

#[test]
fn a_wider_prefix_retains_ordinary_heap_ownership() {
    let _guard = RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut compiled = fai_driver::jit_compile(&db, file).unwrap();
    let constructor = compiled.function(Symbol::intern("nine")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    rt::reset_allocations();
    let value = rt::apply(constructor, &[rt::FAI_UNIT]);
    if cfg!(debug_assertions) {
        assert_eq!(rt::pap_allocations(), 1);
    }
    assert_eq!(rt::read_int(rt::apply(value, &[rt::make_int(-3)])), 42);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn a_dynamic_branch_retains_its_own_argument_on_each_construction() {
    let _guard = RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut compiled = fai_driver::jit_compile(&db, file).unwrap();
    let choose = compiled.function(Symbol::intern("choose")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let a = rt::apply(choose, &[rt::make_int(0), rt::make_str("dynamic")]);
    let b = rt::apply(choose, &[rt::make_int(1), rt::make_str("ignored")]);
    let first = rt::apply(a, &[rt::make_str("!")]);
    let second = rt::apply(b, &[rt::make_str("?")]);
    assert_eq!(rt::read_string(first), b"dynamic!");
    assert_eq!(rt::read_string(second), b"first?");
    rt::fai_drop(first);
    rt::fai_drop(second);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn worker_round_trip_preserves_static_prefixes_across_tasks() {
    let _guard = RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let bundle = fai_driver::build_run_bundle(&db, file).bundle.unwrap();
    let bytes = serde_json::to_vec(&bundle).unwrap();
    let restored = fai_driver::bundle_from_slice(&bytes).unwrap();
    rt::capture_start();
    let exit = fai_driver::jit_run_bundle(&restored);
    assert_eq!((exit, rt::capture_take()), (0, "ok\n".to_owned()));
}

#[test]
fn a_native_partial_relocates_the_target_and_the_stored_values() {
    let (db, file) = program();
    let dir = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(dir.path().join("partials")).unwrap();
    let built = fai_driver::build_native(&db, file, &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let output = std::process::Command::new(built.artifact.unwrap())
        .env("FAI_WORKERS", "2")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"ok\n");
}
