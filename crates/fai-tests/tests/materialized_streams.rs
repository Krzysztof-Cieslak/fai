//! Ownership and allocation bounds for streams over already available values.

use std::sync::Mutex;

use fai_db::Db;
use fai_runtime as rt;
use fai_syntax::Symbol;

static SERIAL: Mutex<()> = Mutex::new(());

fn program() -> fai_driver::CompiledProgram {
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source(
        "Values.fai".into(),
        r#"module Values
public build : Int -> List Int
let build n = List.range 0 n

public roundTrip : List Int -> List Int
let roundTrip xs = Result.withDefault [] (Stream.toList (Stream.fromList xs))

public prepend : List Int -> List Int
let prepend xs = Result.withDefault [] (Stream.toList (Stream.cons 42 (Stream.fromList xs)))

public tail : List Int -> List Int
let tail xs =
  match Stream.uncons (Stream.fromList xs) with
  | Ok (Some (x, rest)) -> Result.withDefault [] (Stream.toList rest)
  | _ -> []

public count : Int -> Int
let count n =
  let source = Stream.iterate (fun x -> x + 1) 0
  Result.withDefault (-1) (Stream.length (Stream.take n source))

public foldList : List Int -> Int
let foldList xs =
  Result.withDefault (-1) (Stream.fold (fun acc x -> acc + x) 0 (Stream.fromList xs))

public reject : List Int -> Int
let reject xs =
  let items = Stream.filter (fun n -> n < 0) (Stream.fromList xs)
  Result.withDefault (-1) (Stream.length items)

public mappedSum : List Int -> Int
let mappedSum xs =
  let items = Stream.map (fun x -> x + 1) (Stream.fromList xs)
  Result.withDefault (-1) (Stream.fold (fun acc x -> acc + x) 0 items)

public main : Runtime -> Unit
let main _ = ()
"#
        .into(),
    );
    fai_driver::jit_compile(&db, db.source_file(id).unwrap()).unwrap()
}

#[track_caller]
fn shared_input_cost(name: &str, n: i64, expected: i64) -> i64 {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = program();
    let build = program.function(Symbol::intern("build")).unwrap();
    let consume = program.function(Symbol::intern(name)).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let input = rt::apply(build, &[rt::make_int(n)]);
    let held = (rt::live_count(), rt::live_bytes());
    rt::reset_allocations();
    let result = rt::apply(consume, &[rt::fai_dup(input)]);
    let allocations = rt::allocations();
    assert_eq!(rt::read_int(result), expected);
    rt::fai_drop(result);
    assert_eq!((rt::live_count(), rt::live_bytes()), held);
    rt::fai_drop(input);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
    allocations
}

#[test]
fn folding_a_shared_list_has_constant_allocation_cost() {
    let n = 100_000;
    let cost = shared_input_cost("foldList", n, n * (n - 1) / 2);
    assert!(cost <= 4, "fold built intermediate steps: {cost}");
}

#[test]
fn a_long_rejected_prefix_needs_no_per_element_suspensions() {
    let cost = shared_input_cost("reject", 100_000, 0);
    assert!(cost <= 8, "rejected elements built intermediate steps: {cost}");
}

#[test]
fn mapping_a_shared_list_needs_only_the_output_step_and_suspension() {
    let n = 2_000;
    let cost = shared_input_cost("mappedSum", n, n * (n + 1) / 2);
    assert!(cost <= 3 * n + 8, "duplicated input steps: {cost}");
}

#[track_caller]
fn transcript(body: &str, expected: &str) {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let source =
        format!("module Main\npublic main : Runtime -> Unit / {{ Console }}\nlet main r =\n{body}");
    let id = db.add_source("Main.fai".into(), source);
    rt::capture_start();
    let result = fai_driver::jit_run_program(&db, db.source_file(id).unwrap());
    let output = rt::capture_take();
    assert_eq!(result.exit_code, 0, "{:?}", result.diagnostics);
    assert_eq!(output, expected);
}

#[test]
fn a_single_pull_runs_predicates_through_the_first_match_only() {
    transcript(
        r#"  let keep x =
    let _ = r.console.writeLine ("test " ++ Int.toString x)
    x >= 3
  let increment x =
    let _ = r.console.writeLine ("map " ++ Int.toString x)
    x + 1
  let source = Stream.fromList [1, 2, 3, 4]
  let mapped = Stream.map increment (Stream.filter keep source)
  let _ = r.console.writeLine "built"
  match Stream.uncons mapped with
  | Ok (Some (x, _)) -> r.console.writeLine (Int.toString x)
  | _ -> r.console.writeLine "wrong"
"#,
        "built\ntest 1\ntest 2\ntest 3\nmap 3\n4\n",
    );
}

#[test]
fn a_list_map_does_not_force_a_second_callback_when_dropped() {
    transcript(
        r#"  let emit x =
    let _ = r.console.writeLine (Int.toString x)
    12 / x
  let mapped = Stream.map emit (Stream.fromList [3, 0])
  let _ = r.console.writeLine "built"
  let result = Stream.toList (Stream.take 1 mapped)
  r.console.writeLine (if result = Ok [4] then "done" else "wrong")
"#,
        "built\n3\ndone\n",
    );
}

#[test]
fn deferred_prefix_and_materialized_suffix_keep_fold_order() {
    transcript(
        r#"  let openSource _ =
    let _ = r.console.writeLine "open"
    Stream.fromList [1, 2, 3]
  let source = Stream.defer openSource
  let visit acc x =
    let _ = r.console.writeLine (Int.toString x)
    acc * 10 + x
  let _ = r.console.writeLine "built"
  let result = Stream.fold visit 0 source
  r.console.writeLine (Int.toString (Result.withDefault (-1) result))
"#,
        "built\nopen\n1\n2\n3\n123\n",
    );
}

#[test]
fn a_suspended_failure_after_rejection_is_reported_once() {
    transcript(
        r#"  let source = Stream.cons 7 (Stream.failed "stop")
  let reject x =
    let _ = r.console.writeLine (Int.toString x)
    false
  let items = Stream.map (fun x -> 1 / 0) (Stream.filter reject source)
  match Stream.fold (fun n x -> n + x) 0 items with
  | Err e -> r.console.writeLine e
  | Ok _ -> r.console.writeLine "wrong"
"#,
        "7\nstop\n",
    );
}

#[test]
fn taking_successors_builds_only_one_tail_and_one_take_suspension_per_element() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = program();
    let count = program.function(Symbol::intern("count")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let measure = |n| {
        rt::reset_allocations();
        let result = rt::apply(count, &[rt::make_int(n)]);
        assert_eq!(rt::read_int(result), n);
        rt::fai_drop(result);
        assert_eq!((rt::live_count(), rt::live_bytes()), before);
        rt::closure_allocations()
    };
    let short = measure(4);
    let long = measure(1028);
    assert!(long <= short + 2048, "extra successor suspensions: {short} → {long}");
}

#[test]
fn collecting_a_shared_list_returns_its_existing_spine() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = program();
    let build = program.function(Symbol::intern("build")).unwrap();
    let round_trip = program.function(Symbol::intern("roundTrip")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let input = rt::apply(build, &[rt::make_int(100_000)]);
    rt::reset_allocations();
    let result = rt::apply(round_trip, &[rt::fai_dup(input)]);
    assert_eq!(result, input);
    assert_eq!(rt::closure_allocations(), 0);
    assert!(rt::allocations() <= 3, "unexpected list traversal: {}", rt::allocations());
    rt::fai_drop(input);
    rt::fai_drop(result);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn prepending_and_pulling_once_preserve_the_shared_suffix() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut program = program();
    let build = program.function(Symbol::intern("build")).unwrap();
    let prepend = program.function(Symbol::intern("prepend")).unwrap();
    let tail = program.function(Symbol::intern("tail")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let input = rt::apply(build, &[rt::make_int(1024)]);
    rt::reset_allocations();
    let extended = rt::apply(prepend, &[rt::fai_dup(input)]);
    let result = rt::apply(tail, &[extended]);
    assert_eq!(result, input);
    assert_eq!(rt::closure_allocations(), 0);
    assert!(rt::allocations() < 20, "copied a list suffix: {}", rt::allocations());
    rt::fai_drop(result);
    rt::fai_drop(input);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}
