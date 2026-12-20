//! Relocated literal data and dynamic owners in scheduled JIT and native programs.

use std::sync::Mutex;

use fai_db::{Db, FaiDatabase};
use fai_runtime as rt;
use fai_syntax::Symbol;

static LOCK: Mutex<()> = Mutex::new(());

const SOURCE: &str = r#"module Main
public type Row = | Gap | Entry String Int (List Int) Bool Char Unit
public interface Increment =
  apply : Int -> Int

public dictionary : Unit -> Increment
let dictionary _ = { Increment with apply n = n + 1 }

public build : Unit -> Row
let build _ = Entry "λ" 9223372036854775807 [2, 5, 8] true '€' ()

public record : Unit -> { label : String, count : Int }
let record _ = { label = "first", count = 7 }

public repeated : Unit -> Int * Int * Int
let repeated _ = (-9223372036854775807, -9223372036854775807, 0)

public blank : Unit -> { name : Option String, code : Option Int }
let blank _ = { name = None, code = None }

public zero : Bool -> { name : Option String, code : Option Int }
let zero present =
  let code = if present then Some 0 else None
  { name = None, code = code }

public absent : { name : Option String, code : Option Int } -> Bool
let absent item = item.name = None && item.code = None

public change : { label : String, count : Int } -> { label : String, count : Int }
let change r = { r with count = r.count + 1 }

public choose : Bool -> String -> Row
let choose flag name =
  let label = if flag then "static" else name
  Entry label 0 [] false 'x' ()

public labelOf : Row -> String
let labelOf r =
  match r with
  | Gap -> "gap"
  | Entry s _ _ _ _ _ -> s

let seven n = if n <= 0 then [] else 7 :: 7 :: seven (n - 1)
let check row =
  match row with
  | Gap -> false
  | Entry name n values b c u ->
    name = "λ" && n + 1 = 0x8000000000000000 && List.reverse values = [8, 5, 2] && b && c = '€' && u = ()

public main : Runtime -> Unit / { Console, Concurrency }
let main r =
  let shared = build ()
  let a = record ()
  let (ok, changed) = Async.parallel2 r.concurrency (fun _ -> check shared) (fun _ -> change a)
  let valid = ok && check (build ()) && check shared && a.count = 7 && changed.count = 8 && (record ()).count = 7 && seven 2 = [7, 7, 7, 7]
  r.console.writeLine (if valid then "ok" else "wrong")
"#;

fn program() -> (FaiDatabase, fai_db::SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Main.fai".into(), SOURCE.into());
    let file = db.source_file(id).unwrap();
    (db, file)
}

#[test]
fn capture_free_dictionary_methods_keep_their_permanent_identity() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut program = fai_driver::jit_compile(&db, file).unwrap();
    let build = program.function(Symbol::intern("dictionary")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    rt::reset_allocations();
    let first = rt::apply(build, &[rt::FAI_UNIT]);
    rt::fai_mark_shared(first);
    let second = rt::apply(build, &[rt::FAI_UNIT]);
    assert_eq!(rt::allocations(), 0);
    assert_eq!(first, second);
    let method = rt::fai_data_field(first, 0);
    assert_eq!(rt::read_int(rt::apply(method, &[rt::make_int(41)])), 42);
    rt::fai_drop(first);
    rt::fai_drop(second);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn a_repeated_constructor_shares_one_immutable_graph_without_heap_objects() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut program = fai_driver::jit_compile(&db, file).unwrap();
    let build = program.function(Symbol::intern("build")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    rt::reset_allocations();
    let first = rt::apply(build, &[rt::FAI_UNIT]);
    rt::fai_mark_shared(first);
    rt::fai_drop(rt::fai_dup(first));
    let second = rt::apply(build, &[rt::FAI_UNIT]);
    assert_eq!(rt::allocations(), 0);
    assert_eq!(first, second);
    assert_eq!(rt::data_tag_of(first), 1);
    assert_eq!(rt::fai_drop_reuse(first), 0);
    rt::fai_drop(second);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn a_shared_wide_literal_box_stays_permanent_in_both_slots() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut program = fai_driver::jit_compile(&db, file).unwrap();
    let repeated = program.function(Symbol::intern("repeated")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    rt::reset_allocations();
    let row = rt::apply(repeated, &[rt::FAI_UNIT]);
    rt::fai_mark_shared(row);
    let first = rt::fai_data_field(row, 0);
    let second = rt::fai_data_field(row, 1);
    assert_eq!(rt::allocations(), 0);
    assert_eq!(rt::read_int(first), -i64::MAX);
    assert_eq!(rt::read_int(second), -i64::MAX);
    rt::fai_drop(row);
    rt::fai_drop(first);
    rt::fai_drop(second);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn both_none_encodings_use_the_uniform_nullary_tag_in_static_fields() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut program = fai_driver::jit_compile(&db, file).unwrap();
    let blank = program.function(Symbol::intern("blank")).unwrap();
    let absent = program.function(Symbol::intern("absent")).unwrap();
    let zero = program.function(Symbol::intern("zero")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    rt::reset_allocations();
    let value = rt::apply(blank, &[rt::FAI_UNIT]);
    assert_eq!(rt::allocations(), 0);
    assert_eq!(rt::apply(absent, &[value]), rt::make_int(1));
    let some = rt::apply(zero, &[rt::make_int(1)]);
    assert_eq!(rt::apply(absent, &[some]), rt::make_int(0));
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn a_record_update_cannot_overwrite_an_immortal_even_with_no_alias() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut program = fai_driver::jit_compile(&db, file).unwrap();
    let record = program.function(Symbol::intern("record")).unwrap();
    let change = program.function(Symbol::intern("change")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let first = rt::apply(record, &[rt::FAI_UNIT]);
    let updated = rt::apply(change, &[first]);
    let original = rt::apply(record, &[rt::FAI_UNIT]);
    assert_eq!(original, first);
    assert_ne!(updated, original);
    assert_eq!(rt::fai_equal(updated, original), rt::make_int(0));
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn dynamic_string_at_a_merge_keeps_its_normal_ownership() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let mut program = fai_driver::jit_compile(&db, file).unwrap();
    let choose = program.function(Symbol::intern("choose")).unwrap();
    let label = program.function(Symbol::intern("labelOf")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let dynamic = rt::apply(choose, &[rt::make_int(0), rt::make_str("dynamic")]);
    let constant = rt::apply(choose, &[rt::make_int(1), rt::make_str("unused")]);
    assert_eq!(rt::fai_equal(rt::apply(label, &[dynamic]), rt::make_str("dynamic")), 3);
    assert_eq!(rt::fai_equal(rt::apply(label, &[constant]), rt::make_str("static")), 3);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn serialized_program_preserves_literal_fields_across_tasks() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program();
    let built = fai_driver::build_run_bundle(&db, file);
    assert!(built.bundle.is_some(), "{:?}", built.diagnostics);
    let bytes = serde_json::to_vec(&built.bundle.unwrap()).unwrap();
    let bundle = fai_driver::bundle_from_slice(&bytes).unwrap();
    rt::capture_start();
    let code = fai_driver::jit_run_bundle(&bundle);
    assert_eq!((code, rt::capture_take()), (0, "ok\n".to_owned()));
}

#[test]
fn native_literal_children_relocate_and_remain_immutable() {
    let (db, file) = program();
    let dir = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(dir.path().join("literals")).unwrap();
    let built = fai_driver::build_native(&db, file, &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let output = std::process::Command::new(built.artifact.unwrap())
        .env("FAI_WORKERS", "2")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"ok\n");
}
