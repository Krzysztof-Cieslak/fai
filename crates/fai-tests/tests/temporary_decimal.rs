//! Immediate decimal readers can use frame storage without exposing it to Fai.

use std::sync::Mutex;

use fai_db::{Db, FaiDatabase};
use fai_runtime as rt;
use fai_syntax::Symbol;
use object::{Object, ObjectSymbol};

static LOCK: Mutex<()> = Mutex::new(());

fn program(source: &str) -> (FaiDatabase, fai_db::SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("M.fai".into(), source.into());
    let file = db.source_file(id).unwrap();
    (db, file)
}

#[track_caller]
fn uses_slot(source: &str, concurrent: bool) -> bool {
    let (db, file) = program(source);
    let bytes = fai_driver::object_code(&db, file, Symbol::intern("read"), concurrent);
    let object = object::File::parse(bytes.as_slice()).unwrap();
    object.symbols().any(|s| s.name().is_ok_and(|name| name.ends_with("fai_format_int_in_slot")))
}

#[test]
fn standalone_length_reads_a_frame_decimal() {
    assert!(uses_slot("module M\nlet read n = String.length (Int.toString n)\n", false));
}

#[test]
fn a_scheduled_comparison_can_read_a_frame_decimal() {
    assert!(uses_slot("module M\nlet read n = Int.toString n = \"-10\"\n", true));
}

#[test]
fn literals_at_the_byte_limit_fit() {
    let padding = "é".repeat(rt::DECIMAL_LITERAL_BYTES / 2);
    let source =
        format!("module M\nlet read n = String.length (\"{padding}\" ++ Int.toString n)\n");
    assert!(uses_slot(&source, false));
}

#[test]
fn one_extra_byte_keeps_heap_storage() {
    let padding = "é".repeat(rt::DECIMAL_LITERAL_BYTES / 2);
    let source = format!(
        "module M\nlet read n = String.length (\"{padding}\" ++ Int.toString n ++ \"!\")\n"
    );
    assert!(!uses_slot(&source, true));
}

#[test]
fn dynamic_prefix_keeps_the_existing_append_path() {
    assert!(!uses_slot("module M\nlet read s n = String.length (s ++ Int.toString n)\n", false));
}

#[test]
fn even_a_borrowed_split_can_retain_a_substring() {
    assert!(!uses_slot(
        "module M\nlet read n = String.split \":\" (\"01234567890123456789\" ++ Int.toString n ++ \":x\")\n",
        true
    ));
}

#[test]
fn returning_the_formatted_string_preserves_its_ownership() {
    assert!(!uses_slot("module M\nlet read n = Int.toString n\n", false));
}

#[test]
fn a_callback_cannot_retain_a_frame_decimal() {
    assert!(!uses_slot("module M\nlet read f n = f (Int.toString n)\n", true));
}

#[test]
fn a_captured_decimal_keeps_its_storage() {
    assert!(!uses_slot(
        "module M\nlet read n =\n  let text = Int.toString n\n  fun _ -> String.length text\n",
        true
    ));
}

#[test]
fn an_earlier_borrow_cannot_shorten_the_returned_values_lifetime() {
    assert!(!uses_slot(
        "module M\nlet read n =\n  let s = Int.toString n\n  (String.length s, s)\n",
        false
    ));
}

#[test]
fn a_conditional_use_keeps_ordinary_storage() {
    assert!(!uses_slot(
        "module M\nlet read test n =\n  let s = Int.toString n\n  if test then String.length s else 0\n",
        false
    ));
}

#[test]
fn two_sequential_readers_allocate_no_temporary_strings() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program(
        r#"module M
public read : Int -> Int
let read n =
  let first = String.length ("é" ++ Int.toString n ++ "🙂")
  let second = String.length (Int.toString (n + 1))
  first + second
public main : Runtime -> Unit
let main rt = ()
"#,
    );
    let mut program = fai_driver::jit_compile(&db, file).unwrap_or_else(|d| panic!("{d:?}"));
    let read = program.function(Symbol::intern("read")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let input = rt::make_int(i64::MIN);
    rt::reset_allocations();
    let result = rt::apply(read, &[input]);
    assert_eq!(rt::read_int(result), 42);
    assert_eq!(rt::allocations(), 0);
    rt::fai_drop(result);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

const SOURCE: &str = r#"module M
let count n total =
  if n <= 0 then total
  else count (n - 1) (total + String.length ("é" ++ Int.toString n ++ "!"))
let split n = String.split ":" ("01234567890123456789" ++ Int.toString n ++ ":x")
public main : Runtime -> Unit / { Console, Concurrency }
let main rt =
  let kept = split 0x8000000000000000
  let (total, found) = Async.parallel2 rt.concurrency (fun _ -> count 10000 0) (fun _ -> String.contains (Int.toString 9223372036854775807) "775")
  let same = kept = ["01234567890123456789-9223372036854775808", "x"]
  rt.console.writeLine (if total = 58894 && found && same then "ok" else "wrong")
"#;

#[test]
fn worker_bundle_preserves_repeated_reads_and_an_escaping_substring() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program(SOURCE);
    let built = fai_driver::build_run_bundle(&db, file);
    assert!(built.bundle.is_some(), "{:?}", built.diagnostics);
    let bytes = serde_json::to_vec(&built.bundle.unwrap()).unwrap();
    let bundle = fai_driver::bundle_from_slice(&bytes).unwrap();
    rt::capture_start();
    let code = fai_driver::jit_run_bundle(&bundle);
    let output = rt::capture_take();
    assert_eq!((code, output.as_str()), (0, "ok\n"));
}

#[test]
fn two_native_workers_preserve_repeated_reads_and_an_escaping_substring() {
    let (db, file) = program(SOURCE);
    let dir = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(dir.path().join("decimal")).unwrap();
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
fn changing_a_reader_to_an_escape_matches_clean_emission() {
    let first = "module M\nlet read n = String.length (Int.toString n)\n";
    let second = "module M\nlet read n = String.trim (Int.toString n)\n";
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", first)], &[("M.fai", second)]],
        |db, files| {
            (*fai_driver::object_code(
                db,
                db.source_file(files[0]).unwrap(),
                Symbol::intern("read"),
                true,
            ))
            .clone()
        },
    );
}
