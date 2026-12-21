//! Direct Result returns containing concrete unions, including cross-module edits.

use std::sync::Mutex;

use fai_db::{AllocationControl, Db, FaiDatabase, Setter};
use fai_runtime as rt;
use fai_syntax::Symbol;

static RUN: Mutex<()> = Mutex::new(());

#[path = "union_returns/layouts.rs"]
mod layouts;

const PRODUCER: &str = r#"module Producer
public type Value = | Empty | Number Int | Real Float | Node String Value
public type Reason = | Missing | Negative Int
public opaque type Amount = | Amount Int

public amount : Int -> Result Amount String
let amount n = if n < 0 then Err "negative" else Ok (Amount n)

public number : Amount -> Int
let number amt = match amt with | Amount n -> n

public type Row = { z : Amount, a : String, x : Int, y : String }
public row : Int -> Result Row (String * String * Amount)
let row n =
  let s = Int.toString n
  if n < 0 then Err (s, s, Amount n)
  else Ok { z = Amount n, a = s, x = n, y = s }

public invoke : (Int -> 'a) -> Int -> 'a
let invoke f n = f n

public make : Int -> Result Value Reason
let make n =
  if n < 0 then Err (Negative n)
  else if n = 0 then Ok Empty else Ok (Number n)

public nested : Int -> Result (Value * Value) Reason
let nested n =
  let item = Node (Int.toString n) (Number n)
  Ok (item, item)

public real : Int -> Result Value Reason
let real bits = Ok (Real (Float.fromBits bits))
"#;

const CONSUMER: &str = r#"module Main
public amount : Int -> Int
let amount n =
  match Producer.amount n with
  | Ok value -> Producer.number value
  | Err message -> String.length message

public call : (Int -> Result Producer.Amount String) -> Int -> Int
let call f n =
  match f n with
  | Ok value -> Producer.number value
  | Err message -> String.length message

public link : String -> Result (Url * Headers * String) String
let link s =
  match Url.parse s with
  | Err e -> Err e
  | Ok u -> Ok (u, Headers.fromList [("X", s)], s)

public valid : String -> Bool
let valid s =
  match link s with
  | Err e -> e <> ""
  | Ok (url, fields, text) -> Url.toString url = text && Headers.get "x" fields = Some s

public read : Int -> Int
let read n =
  match Producer.make n with
  | Ok Producer.Empty -> 0
  | Ok (Producer.Number i) -> i
  | Err (Producer.Negative i) -> i
  | _ -> 99

public inspect : Int -> Int
let inspect n =
  match Producer.nested n with
  | Ok (Producer.Node text _, Producer.Node _ (Producer.Number i)) -> String.length text + i
  | _ -> -1

public bits : Int -> Int
let bits n =
  match Producer.real n with
  | Ok (Producer.Real value) -> Float.toBits value
  | _ -> 0

public via : (Int -> Result Producer.Value Producer.Reason) -> Int -> Int
let via f n =
  match f n with
  | Ok (Producer.Number k) -> k
  | _ -> 0

let verifyRow n =
  let saved = Producer.invoke Producer.row n
  let text = Int.toString n
  let valid =
    match saved with
    | Ok row -> n >= 0 && row.a = text && row.y = text && row.x = n && Producer.number row.z = n
    | Err (a, b, value) -> n < 0 && a = text && b = text && Producer.number value = n
  valid && saved = Producer.row n

public main : Runtime -> Unit / { Console, Concurrency }
let main rt =
  let (a, b) = Async.parallel2 rt.concurrency (fun _ -> inspect 42) (fun _ -> via Producer.make 9)
  let ok = a = 44 && b = 9 && read (-5) = -5 && read 0 = 0 && bits 0xfff8000000000082 = 0xfff8000000000082
  let hidden = amount 41 = 41 && amount (-3) = 8 && call Producer.amount 100 = 100
  let fields = valid "/items?q=雪" && valid "https://[::1]:8080/a" && valid "http://"
  let rows = verifyRow 0x7fffffffffffffff && verifyRow 0x8000000000000000
  rt.console.writeLine (if ok && hidden && fields && rows then "ok" else "wrong")
"#;

fn program(control: AllocationControl) -> (FaiDatabase, fai_db::SourceFile) {
    sources(control, PRODUCER, CONSUMER)
}

fn sources(
    control: AllocationControl,
    producer: &str,
    consumer: &str,
) -> (FaiDatabase, fai_db::SourceFile) {
    let mut db = FaiDatabase::new();
    db.set_allocation_control(control);
    fai_types::std_lib::load_std(&mut db);
    db.add_source("Producer.fai".into(), producer.into());
    let id = db.add_source("Main.fai".into(), consumer.into());
    let file = db.source_file(id).unwrap();
    (db, file)
}

#[track_caller]
fn allocation_count(control: AllocationControl, n: i64, expected: i64) {
    let _guard = RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program(control);
    let mut program = fai_driver::jit_compile(&db, file).unwrap();
    let read = program.function(Symbol::intern("read")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    rt::reset_allocations();
    let result = rt::apply(read, &[rt::make_int(n)]);
    assert_eq!(rt::read_int(result), n);
    assert_eq!(rt::allocations(), expected);
    rt::fai_drop(result);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn a_cross_file_opaque_union_does_not_need_an_outer_result_cell() {
    let _guard = RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program(AllocationControl::Enabled);
    let mut program = fai_driver::jit_compile(&db, file).unwrap();
    let amount = program.function(Symbol::intern("amount")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    rt::reset_allocations();
    let result = rt::apply(amount, &[rt::make_int(73)]);
    assert_eq!(rt::read_int(result), 73);
    assert_eq!(rt::allocations(), 1);
    rt::fai_drop(result);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn a_positive_input_allocates_only_the_union() {
    allocation_count(AllocationControl::Enabled, 42, 1);
}

#[test]
fn the_error_payload_owns_just_its_number_cell() {
    allocation_count(AllocationControl::Enabled, -7, 1);
}

#[test]
fn nullary_success_has_no_heap_cell() {
    allocation_count(AllocationControl::Enabled, 0, 0);
}

#[test]
fn disabling_scalar_replacement_keeps_both_cells() {
    allocation_count(AllocationControl::NoScalarReplacement, 42, 2);
}

#[test]
fn the_worker_preserves_repeated_fields_and_first_class_wrappers() {
    let (db, file) = program(AllocationControl::Enabled);
    check_worker(&db, file);
}

#[track_caller]
fn check_worker(db: &FaiDatabase, file: fai_db::SourceFile) {
    let built = fai_driver::build_run_bundle(db, file);
    assert!(built.bundle.is_some(), "{:?}", built.diagnostics);
    let bytes = serde_json::to_vec(&built.bundle.unwrap()).unwrap();
    let bundle = fai_driver::bundle_from_slice(&bytes).unwrap();
    let _guard = RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = (rt::live_count(), rt::live_bytes());
    rt::capture_start();
    let code = fai_driver::jit_run_bundle(&bundle);
    assert_eq!((code, rt::capture_take()), (0, "ok\n".to_owned()));
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn native_union_payloads_keep_scalar_slots_and_ownership() {
    let (db, file) = program(AllocationControl::Enabled);
    check_native(&db, file);
}

#[track_caller]
fn check_native(db: &FaiDatabase, file: fai_db::SourceFile) {
    let dir = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(dir.path().join("unions")).unwrap();
    let built = fai_driver::build_native(db, file, &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let output = std::process::Command::new(built.artifact.unwrap())
        .env("FAI_WORKERS", "2")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"ok\n");
}

#[test]
fn adding_a_resource_variant_changes_the_abi_and_rebuilds_the_caller() {
    let source = "module A\npublic type T = | Number Int\npublic make : Int -> Result T String\nlet make n = Ok (Number n)\n";
    check_resource_edit(source);
}

#[test]
fn a_hidden_resource_variant_invalidates_the_caller_with_the_same_public_signature() {
    let source = "module A\npublic opaque type T = | Number Int\npublic make : Int -> Result T String\nlet make n = Ok (Number n)\n";
    check_resource_edit(source);
}

#[track_caller]
fn check_resource_edit(source: &str) {
    let edited = source.replace("Number Int", "Number Int | Resource Reader");
    let caller = "module B\npublic success : Int -> Bool\nlet success n = match A.make n with | Ok _ -> true | Err _ -> false\n";
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("A.fai", source), ("B.fai", caller)], &[("A.fai", &edited), ("B.fai", caller)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let layout = fai_core::abi::abi(db, file, Symbol::intern("make")).tagged_result();
            assert_eq!(layout.is_some(), !file.text(db).contains("Resource"));
            (*fai_driver::object_code(
                db,
                db.source_file(files[1]).unwrap(),
                Symbol::intern("success"),
                true,
            ))
            .clone()
        },
    );
}

#[test]
fn updating_a_body_without_changing_the_union_keeps_caller_code_cached() {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Producer.fai".into(), PRODUCER.into());
    let producer = db.source_file(id).unwrap();
    let id = db.add_source("Main.fai".into(), CONSUMER.into());
    let caller = db.source_file(id).unwrap();
    let read = Symbol::intern("read");
    let before = fai_driver::object_code(&db, caller, read, true);
    db.enable_event_log();
    producer.set_text(&mut db).to(PRODUCER.replace("n = 0", "n = 1"));
    let after = fai_driver::object_code(&db, caller, read, true);
    assert_eq!(before, after);
    assert!(!db.take_events().iter().any(|event| event.contains("object_code")));
}

mod proptests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn both_result_arms_preserve_full_width_integers_and_release_all_storage() {
        let _guard = RUN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (db, file) = program(AllocationControl::Enabled);
        let mut program = fai_driver::jit_compile(&db, file).unwrap();
        let read = program.function(Symbol::intern("read")).unwrap();
        let before = (rt::live_count(), rt::live_bytes());
        proptest::test_runner::TestRunner::default()
            .run(&any::<i64>(), |n| {
                let value = rt::apply(read, &[rt::make_int(n)]);
                prop_assert_eq!(rt::read_int(value), n);
                rt::fai_drop(value);
                prop_assert_eq!((rt::live_count(), rt::live_bytes()), before);
                Ok(())
            })
            .unwrap();
    }
}
