//! Owned aggregate results across direct, first-class and worker boundaries.

use std::sync::{Mutex, MutexGuard};

use fai_db::{AllocationControl, Db, FaiDatabase, Setter};
use fai_runtime as rt;
use fai_syntax::Symbol;

static LOCK: Mutex<()> = Mutex::new(());

const PRODUCER: &str = r#"module Producer
public type Row = { z : String, count : Int, a : String }
public type Problem = { reason : String, code : Int }

public pair : Int -> String * String
let pair n =
  let s = Int.toString n
  (s, s)

public walk : Int -> String -> String -> String * String
let walk n x y = if n <= 0 then (x, y) else walk (n - 1) y x

public optional : Int -> String * Option String
let optional n = if n < 0 then ("missing", None) else ("present", Some (Int.toString n))

public make : Int -> Result Row Problem
let make n =
  if n < 0 then Err { reason = Int.toString n, code = n }
  else Ok { z = "end", count = n, a = Int.toString n }

public pass : Result Row Problem -> Result Row Problem
let pass result = result

public maybe : Int -> Result (Option Int * String) String
let maybe n =
  if n < 0 then Err (Int.toString n)
  else if n = 0 then Ok (None, "empty")
  else Ok (Some n, "value")

public fromBox : (String * String) -> String * String
let fromBox pair = pair

public fromGeneric : (Unit -> String * String) -> String * String
let fromGeneric f = f ()

public project : Int -> String * String
let project n =
  let both = (pair n, Int.toString n)
  match both with | (p, _) -> p

public nested : Int -> Result (Option (Option String)) String
let nested n =
  if n < 0 then Err (Int.toString n)
  else if n = 0 then Ok None
  else if n = 1 then Ok (Some None)
  else Ok (Some (Some (Int.toString n)))

public rowWithOption : Int -> Result { text : Option String, id : Int } String
let rowWithOption n =
  if n < 0 then Err (Int.toString n)
  else Ok { text = if n = 0 then None else Some (Int.toString n), id = n }

public effectful : Int -> Result Row Problem / { Console }
let effectful n =
  let _ = stdConsole.writeLine "producer"
  make n

public state : Int -> Result (Int * Option String) String
let state n = Ok (n, Some (Int.toString n))

public unwrap : Int -> Int * Option String
let unwrap n = match state n with | Ok pair -> pair | Err s -> (0, Some s)
"#;

const CONSUMER: &str = r#"module Main
public lengths : Int -> Int
let lengths n =
  let (x, y) = Producer.pair n
  String.length x + String.length y

public first : Int -> String
let first n =
  let (x, _) = Producer.pair n
  x

public record : Int -> Int
let record n =
  match Producer.make n with
  | Ok row -> row.count + String.length row.a + String.length row.z
  | Err problem -> problem.code + String.length problem.reason

public ignored : Int -> Bool
let ignored n = match Producer.make n with | Ok _ -> true | Err _ -> false

public roundtrip : Int -> Int
let roundtrip n =
  let original = Producer.make n
  let copy = Producer.pass original
  if original = copy then
    match copy with
    | Ok row -> row.count
    | Err problem -> problem.code
  else 0

public capture : Int -> String
let capture n =
  match Producer.make n with
  | Ok row ->
    let f = fun _ -> row
    let updated = { row with z = "new" }
    (f ()).z ++ updated.z ++ row.a
  | Err problem -> problem.reason

public choose : Int -> Int
let choose n =
  match Producer.maybe n with
  | Ok (Some x, _) -> x
  | Ok (None, text) -> String.length text
  | Err error -> String.length error

public firstClass : Int -> Result Producer.Row Producer.Problem
let firstClass n = Producer.make n

public boxedPair : Int -> String * String
let boxedPair n = Producer.pair n

public indirect : Int -> String
let indirect n =
  let (x, y) = Producer.fromGeneric (fun _ -> Producer.project n)
  x ++ y

public readState : Int -> Int
let readState n =
  let (number, _) = Producer.unwrap n
  number

public nested : Int -> String
let nested n =
  match Producer.nested n with
  | Err text -> text
  | Ok None -> "none"
  | Ok (Some None) -> "inner"
  | Ok (Some (Some s)) -> s

public optionalField : Int -> String
let optionalField n =
  match Producer.rowWithOption n with
  | Err text -> text
  | Ok row -> Option.withDefault "absent" row.text ++ ":" ++ Int.toString row.id

public effects : Int -> String / { Console }
let effects n =
  let row = Producer.effectful n
  let _ = stdConsole.writeLine "consumer"
  match row with
  | Err problem -> problem.reason
  | Ok data -> data.a

public selected : Int -> Int
let selected n =
  let item = if n = 0 then Producer.make (-12) else Producer.make n
  match item with
  | Ok row -> row.count + String.length row.a
  | Err problem -> problem.code + String.length problem.reason

public selectedOption : Int -> Int
let selectedOption n =
  let value = if n = 0 then Ok (None, "missing") else Producer.maybe n
  match value with
  | Ok (Some x, _) -> x
  | Ok (None, text) -> String.length text
  | Err error -> String.length error

public main : Runtime -> Unit / { Console, Concurrency }
let main runtime =
  let (x, y) = Async.parallel2 runtime.concurrency
    (fun _ -> Producer.walk 100001 "left" "right")
    (fun _ -> Producer.optional 17)
  let (a, b) = Producer.fromBox x
  let (present, value) = y
  let (_, missing) = Producer.optional (-1)
  let ok = missing = None && choose 0 = 5 && choose (-9) = 2 && choose 9223372036854775807 = 9223372036854775807
  let options = nested 0 = "none" && nested 1 = "inner" && nested 17 = "17" && nested (-9) = "-9"
  let fields = optionalField 0 = "absent:0" && optionalField 3 = "3:3" && optionalField (-12) = "-12"
  let picks = selected 0 = -9 && selected 42 = 44 && selectedOption 0 = 7 && selectedOption 9223372036854775807 = 9223372036854775807
  let good = ok && options && fields && picks && record 42 = 47 && record (-12) = -9 && roundtrip (-9223372036854775808) = -9223372036854775808
  runtime.console.writeLine (if good then a ++ b ++ present ++ Option.withDefault "?" value else "wrong")
"#;

fn program(control: AllocationControl) -> (FaiDatabase, fai_db::SourceFile) {
    let mut db = FaiDatabase::new();
    db.set_allocation_control(control);
    fai_types::std_lib::load_std(&mut db);
    db.add_source("Producer.fai".into(), PRODUCER.into());
    let id = db.add_source("Main.fai".into(), CONSUMER.into());
    let file = db.source_file(id).unwrap();
    (db, file)
}

struct Harness {
    program: fai_driver::CompiledProgram,
    _guard: MutexGuard<'static, ()>,
}

impl Harness {
    fn new(control: AllocationControl) -> Self {
        let guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (db, file) = program(control);
        let program = fai_driver::jit_compile(&db, file).unwrap();
        Self { program, _guard: guard }
    }

    #[track_caller]
    fn check(&mut self, name: &str, n: i64, inspect: impl FnOnce(rt::Value)) {
        let function = self.program.function(Symbol::intern(name)).unwrap();
        let before = (rt::live_count(), rt::live_bytes());
        let input = rt::make_int(n);
        rt::reset_allocations();
        let result = rt::apply(function, &[input]);
        inspect(result);
        rt::fai_drop(result);
        assert_eq!((rt::live_count(), rt::live_bytes()), before);
    }
}

#[test]
fn repeated_owned_pair_fields_share_one_string() {
    Harness::new(AllocationControl::Enabled).check("lengths", 42, |v| {
        assert_eq!(rt::read_int(v), 4);
        assert_eq!(
            rt::allocations(),
            if cfg!(target_os = "windows") && cfg!(target_arch = "x86_64") { 2 } else { 1 }
        );
    });
}

#[test]
fn a_uniform_result_slot_converts_to_the_raw_int_state_abi() {
    Harness::new(AllocationControl::Enabled).check("readState", 42, |v| {
        assert_eq!(rt::read_int(v), 42);
    });
}

#[test]
fn a_forwarded_full_width_integer_releases_its_transport_box() {
    Harness::new(AllocationControl::Enabled).check("readState", i64::MIN, |v| {
        assert_eq!(rt::read_int(v), i64::MIN);
    });
}

#[test]
fn boxed_callback_and_nested_pair_projection_transfer_both_references() {
    Harness::new(AllocationControl::Enabled).check("indirect", 42, |v| {
        assert_eq!(rt::read_string(v), b"4242");
    });
}

#[test]
fn unused_owned_pair_field_drops_only_its_reference() {
    Harness::new(AllocationControl::Enabled).check("first", 42, |v| {
        assert_eq!(rt::read_string(v), b"42");
    });
}

#[test]
fn disabled_scalar_replacement_materializes_the_pair() {
    Harness::new(AllocationControl::NoScalarReplacement).check("lengths", 42, |v| {
        assert_eq!(rt::read_int(v), 4);
        assert_eq!(rt::allocations(), 2);
    });
}

#[test]
fn direct_success_needs_only_its_dynamic_string() {
    Harness::new(AllocationControl::Enabled).check("record", 42, |v| {
        assert_eq!(rt::read_int(v), 47);
        assert_eq!(rt::allocations(), 1);
    });
}

#[test]
fn narrower_error_record_does_not_read_success_slots() {
    Harness::new(AllocationControl::Enabled).check("record", -12, |v| {
        assert_eq!(rt::read_int(v), -9);
        assert_eq!(rt::allocations(), 1);
    });
}

#[test]
fn disabled_scalar_replacement_materializes_record_and_result() {
    Harness::new(AllocationControl::NoScalarReplacement).check("record", 42, |v| {
        assert_eq!(rt::read_int(v), 47);
        assert_eq!(rt::allocations(), 3);
    });
}

#[test]
fn discarding_a_record_releases_all_active_components() {
    Harness::new(AllocationControl::Enabled).check("ignored", i64::MAX, |v| {
        assert_eq!(v, 3);
    });
}

#[test]
fn first_class_return_rebuilds_the_outer_and_inner_cells() {
    Harness::new(AllocationControl::Enabled).check("firstClass", 42, |v| {
        assert_eq!(rt::allocations(), 3);
        let row = rt::fai_data_field(v, 0);
        let a = rt::fai_data_field(row, 0);
        assert_eq!(rt::read_string(a), b"42");
        rt::fai_drop(a);
        rt::fai_drop(row);
    });
}

#[test]
fn first_class_pair_rebuilds_one_cell() {
    Harness::new(AllocationControl::Enabled).check("boxedPair", 42, |v| {
        assert_eq!(rt::allocations(), 2);
        let second = rt::fai_data_field(v, 1);
        assert_eq!(rt::read_string(second), b"42");
        rt::fai_drop(second);
    });
}

#[test]
fn captured_record_and_update_preserve_the_original() {
    Harness::new(AllocationControl::Enabled).check("capture", 42, |v| {
        assert_eq!(rt::read_string(v), b"endnew42");
    });
}

#[test]
fn record_return_preserves_producer_and_consumer_effect_order() {
    let mut h = Harness::new(AllocationControl::Enabled);
    rt::capture_start();
    h.check("effects", 42, |v| assert_eq!(rt::read_string(v), b"42"));
    assert_eq!(rt::capture_take(), "producer\nconsumer\n");
}

#[test]
fn a_full_width_field_survives_next_to_an_optional_string() {
    Harness::new(AllocationControl::Enabled).check("optionalField", i64::MAX, |v| {
        assert_eq!(rt::read_string(v), b"9223372036854775807:9223372036854775807");
    });
}

#[test]
fn nested_none_keeps_its_outer_some() {
    Harness::new(AllocationControl::Enabled).check("nested", 1, |v| {
        assert_eq!(rt::read_string(v), b"inner");
    });
}

#[test]
fn run_bundle_preserves_owned_slots_and_recursive_returns() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program(AllocationControl::Enabled);
    let built = fai_driver::build_run_bundle(&db, file);
    assert!(built.bundle.is_some(), "{:?}", built.diagnostics);
    let bytes = serde_json::to_vec(&built.bundle.unwrap()).unwrap();
    let bundle = fai_driver::bundle_from_slice(&bytes).unwrap();
    rt::capture_start();
    let code = fai_driver::jit_run_bundle(&bundle);
    let output = rt::capture_take();
    assert_eq!((code, output.as_str()), (0, "rightleftpresent17\n"));
}

#[test]
fn native_scheduler_transfers_owned_aggregate_results() {
    let (db, file) = program(AllocationControl::Enabled);
    let dir = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(dir.path().join("returns")).unwrap();
    let built = fai_driver::build_native(&db, file, &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let output = std::process::Command::new(built.artifact.unwrap())
        .env("FAI_WORKERS", "2")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"rightleftpresent17\n");
}

#[test]
fn a_return_layout_edit_recompiles_the_caller_like_a_clean_build() {
    let producer = "module A\npublic make : String -> String * String\nlet make x = (x, x)\n";
    let edited =
        producer.replace("String * String", "String * Float").replace("(x, x)", "(x, 1.0)");
    let caller = "module B\npublic read : String -> String\nlet read s = match A.make s with | (a, _) -> a\n";
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("A.fai", producer), ("B.fai", caller)], &[("A.fai", &edited), ("B.fai", caller)]],
        |db, files| {
            (*fai_driver::object_code(
                db,
                db.source_file(files[1]).unwrap(),
                Symbol::intern("read"),
                true,
            ))
            .clone()
        },
    );
}

#[test]
fn a_record_body_edit_does_not_invalidate_an_unchanged_caller() {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let source = "module A\npublic make : Int -> Result { text : String, id : Int } String\nlet make n = Ok { id = n, text = \"before\" }\n";
    let producer = db.add_source("A.fai".into(), source.into());
    let caller = db.add_source("B.fai".into(), "module B\npublic read : Int -> String\nlet read n = match A.make n with | Ok r -> r.text | Err e -> e\n".into());
    let producer = db.source_file(producer).unwrap();
    let caller = db.source_file(caller).unwrap();
    let read = Symbol::intern("read");
    let before = fai_driver::object_code(&db, caller, read, true);
    db.enable_event_log();
    producer.set_text(&mut db).to(source.replace("before", "after"));
    let after = fai_driver::object_code(&db, caller, read, true);
    assert_eq!(before, after);
    assert!(!db.take_events().iter().any(|event| event.contains("object_code")));
}

mod proptests {
    use super::*;
    use proptest::prelude::*;
    use std::cell::RefCell;

    #[test]
    fn boxed_passthrough_and_split_alias_agree_over_all_ints() {
        let h = RefCell::new(Harness::new(AllocationControl::Enabled));
        let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
            cases: 128,
            ..ProptestConfig::default()
        });
        runner
            .run(&any::<i64>(), |n| {
                h.borrow_mut().check("roundtrip", n, |v| assert_eq!(rt::read_int(v), n));
                Ok(())
            })
            .unwrap();
    }
}
