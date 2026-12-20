//! Concurrent native array reads and appends retain generic representations and owners.
use fai_db::{Db, FaiDatabase};
use fai_runtime as rt;
use fai_syntax::Symbol;
use std::sync::Mutex;

static LOCK: Mutex<()> = Mutex::new(());

fn program() -> (FaiDatabase, fai_db::SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    db.add_source(
        "Access.fai".into(),
        r#"module Access
public at : Int -> Array 'a -> 'a
let at i values = Array.unsafeGet i values
public append : 'a -> Array 'a -> Array 'a
let append item values = Array.push item values
public replace : 'a -> Array 'a -> Array 'a
let replace item values = Array.unsafeSet 0 item values
"#
        .into(),
    );
    let id = db.add_source("Main.fai".into(), r#"module Main
let fill n xs =
  if n = 0 then xs else fill (n - 1) (Array.push (Int.toFloat n) xs)

public floats : Int -> Array Float
let floats n = fill n (Array.withCapacity n)

public appendWide : Array Int -> Array Int
let appendWide xs = Array.push 9223372036854775807 xs

public appendWord : String -> Array String -> Array String
let appendWord word xs = Array.push word xs

public generated : Int -> Array Float
let generated n = Array.init n (fun i -> Int.toFloat (i + 1))

let replaceLoop n xs =
  if n = 0 then xs else replaceLoop (n - 1) (Array.unsafeSet (n - 1) (Int.toFloat n) xs)

public replaced : Int -> Array Float
let replaced n = replaceLoop n (floats n)

public main : Runtime -> Unit / { Console, Concurrency }
let main r =
  let nan = Float.fromBits 9221120237041090626
  let numbers = Access.append 3.5 (Access.append nan (Array.withCapacity 2))
  let words = Access.append "second" (Array.push "kept" (Array.withCapacity 8))
  let (first, second) = Async.parallel2 r.concurrency (fun _ -> Access.at 0 numbers) (fun _ -> Access.at 0 words)
  let updated = Array.unsafeSet 0 "new" words
  let wide = appendWide Array.empty
  let result = Async.parallel r.concurrency [fun _ -> Access.at 0 wide, fun _ -> Array.length numbers]
  let (grown, copy) = Async.parallel2 r.concurrency (fun _ -> Array.push (-0.0) numbers) (fun _ -> appendWord "third" words)
  let distinct = Array.length numbers = 2 && Array.length words = 2 && Access.at 2 copy = "third" && Float.toBits (Access.at 2 grown) = 0x8000000000000000
  let tags = Access.append None (Access.append (Some nan) (Array.withCapacity 3))
  let nested = Array.toList tags = [Some nan, None]
  let built = Array.toList (floats 3) = [3.0, 2.0, 1.0] && Array.toList (generated 3) = [1.0, 2.0, 3.0]
  let generic = Access.replace nan (replaced 2)
  let boxed = Access.replace 0 wide
  let slots = Float.toBits (Access.at 0 generic) = Float.toBits nan && Access.at 0 boxed = 0 && Access.at 0 wide = 9223372036854775807
  r.console.writeLine (if distinct && nested && built && slots && Float.toBits first = Float.toBits nan && second = "kept" && Access.at 0 words = "kept" && Access.at 0 updated = "new" && result = [9223372036854775807, 2] then "ok" else "wrong")
"#.into());
    let file = db.source_file(id).unwrap();
    (db, file)
}

#[track_caller]
fn check_float_builder(name: &str, first: f64, last: f64) {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut program = fai_driver::jit_compile(&db, file).unwrap();
    let build = program.function(Symbol::intern(name)).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    rt::reset_allocations();
    let xs = rt::apply(build, &[rt::make_int(1024)]);
    assert_eq!(rt::allocations(), 1, "only the preallocated array should be needed");
    assert_eq!(rt::array_copies(), 0);
    let first_value = rt::fai_array_get_borrowed(xs, rt::make_int(0));
    let last_value = rt::fai_array_get_borrowed(xs, rt::make_int(1023));
    assert_eq!((rt::read_float(first_value), rt::read_float(last_value)), (first, last));
    rt::fai_drop(first_value);
    rt::fai_drop(last_value);
    rt::fai_drop(xs);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn scheduled_float_pushes_need_only_the_preallocated_buffer() {
    check_float_builder("floats", 1024.0, 1.0);
}

#[test]
fn scheduled_reserved_float_pushes_also_keep_raw_slots() {
    check_float_builder("generated", 1.0, 1024.0);
}

#[test]
fn scheduled_float_replacements_need_no_boxed_values() {
    check_float_builder("replaced", 1.0, 1024.0);
}

#[test]
fn a_singly_owned_atomic_array_still_uses_the_runtime_copy() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut program = fai_driver::jit_compile(&db, file).unwrap();
    let append = program.function(Symbol::intern("appendWide")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let input = rt::fai_mark_shared(rt::fai_array_with_capacity(rt::make_int(8)));
    rt::reset_allocations();
    let updated = rt::apply(append, &[input]);
    assert_ne!(updated, input);
    assert_eq!(rt::array_copies(), 1);
    let value = rt::fai_array_get(updated, rt::make_int(0));
    assert_eq!(rt::read_int(value), i64::MAX);
    rt::fai_drop(value);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn scheduled_set_keeps_the_bounds_trap_even_with_spare_capacity() {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Main.fai".into(), r#"module Main
public main : Runtime -> Unit / { Concurrency, Console }
let main r =
  let xs = r.concurrency.scope (fun _ -> Array.unsafeSet 1 3.5 (Array.push 1.0 (Array.withCapacity 8)))
  r.console.writeLine (Int.toString (Array.length xs))
"#.into());
    let dir = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(dir.path().join("bounds")).unwrap();
    let built = fai_driver::build_native(&db, db.source_file(id).unwrap(), &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let output = std::process::Command::new(built.artifact.unwrap()).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("array index out of bounds"));
}

#[test]
fn worker_generic_reads_preserve_aliases_and_float_bits() {
    let _guard = LOCK.lock().unwrap();
    let (db, file) = program();
    let bundle = fai_driver::build_run_bundle(&db, file).bundle.unwrap();
    let bytes = serde_json::to_vec(&bundle).unwrap();
    let bundle = fai_driver::bundle_from_slice(&bytes).unwrap();
    fai_runtime::capture_start();
    let code = fai_driver::jit_run_bundle(&bundle);
    let output = fai_runtime::capture_take();
    assert_eq!((code, output.as_str()), (0, "ok\n"));
}

#[test]
fn native_generic_reads_preserve_aliases_and_float_bits() {
    let (db, file) = program();
    let directory = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(directory.path().join("arrays")).unwrap();
    let built = fai_driver::build_native(&db, file, &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let result = std::process::Command::new(built.artifact.unwrap())
        .env("FAI_WORKERS", "2")
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(result.stdout, b"ok\n");
}
