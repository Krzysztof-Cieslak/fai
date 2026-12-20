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

public main : Runtime -> Unit
let main _ = ()
"#
        .into(),
    );
    fai_driver::jit_compile(&db, db.source_file(id).unwrap()).unwrap()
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
