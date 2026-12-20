//! Short UTF-8 literal comparisons on dynamic inputs, in both operand orders.

use std::sync::Mutex;

use fai_db::{Db, FaiDatabase, SourceFile};
use fai_runtime as rt;
use fai_syntax::Symbol;

static LOCK: Mutex<()> = Mutex::new(());

fn program(source: String) -> (FaiDatabase, SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Main.fai".into(), source);
    let file = db.source_file(id).unwrap();
    (db, file)
}

#[track_caller]
fn check(literal: &str, input: &str) {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let source = format!(
        r#"module Main
public check : String -> Bool -> Bool
let check text expected =
  let same = text = {literal:?}
  let different = {literal:?} <> text
  let matched = match text with | {literal:?} -> true | _ -> false
  same = expected && different <> expected && matched = expected
public main : Runtime -> Unit
let main r = ()
"#
    );
    let (db, file) = program(source);
    let mut program = fai_driver::jit_compile(&db, file).unwrap();
    let compare = program.function(Symbol::intern("check")).unwrap();
    let before = (rt::live_count(), rt::live_bytes());
    let value = rt::make_str(input);
    let expected = rt::make_int(i64::from(literal == input));
    rt::reset_allocations();
    let result = rt::apply(compare, &[rt::fai_dup(value), expected]);
    assert_eq!(rt::read_int(result), 1, "{literal:?} vs {input:?}");
    assert_eq!(rt::allocations(), 0);
    assert_eq!(rt::read_string(value), input.as_bytes());
    rt::fai_drop(value);
    assert_eq!((rt::live_count(), rt::live_bytes()), before);
}

#[test]
fn a_shorter_input_does_not_require_literal_sized_storage() {
    check("1234567812345678", "");
}

#[test]
fn empty_input_matches_an_empty_literal() {
    check("", "");
}

#[test]
fn equal_length_distinct_utf8_values_are_not_equal() {
    check("é🙂z", "é🙂x");
}

#[test]
fn high_bits_and_an_embedded_nul_compare_exactly() {
    check("λ\0❤️", "λ\0❤️");
}

#[test]
fn a_difference_in_the_middle_of_two_words_is_observed() {
    check("0123456789abcdef", "0123456x89abcdef");
}

#[test]
fn non_power_of_two_lengths_check_the_overlapping_bytes() {
    check("abçde", "abćde");
}

#[test]
fn the_runtime_fallback_compares_long_substring_views() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (db, file) = program(
        r#"module Main
public main : Runtime -> Unit / { Console }
let main r =
  let view = String.substring 1 40 ("_" ++ String.joinArray "" (Array.repeat 40 "é") ++ "_")
  let ok = view = "éééééééééééééééééééééééééééééééééééééééé" && view <> "é"
  r.console.writeLine (if ok then "yes" else "no")
"#
        .into(),
    );
    rt::capture_start();
    let result = fai_driver::jit_run_program(&db, file);
    let output = rt::capture_take();
    assert_eq!((result.exit_code, output.as_str()), (0, "yes\n"), "{:?}", result.diagnostics);
}

const SOURCE: &str = r#"module Main
public accepts : String -> Bool
let accepts s = "λ\0x" = s && s <> "λ\0y"
public main : Runtime -> Unit / { Concurrency, Console }
let main r =
  let get u =
    let _ = r.console.writeLine "once"
    String.join "" ["λ", "\0", "x"]
  let s = get ()
  let (a, b) = Async.parallel2 r.concurrency (fun _ -> accepts s) (fun _ -> s = "λ\0x")
  r.console.writeLine (if a && b && String.length s = 3 then "ok" else "wrong")
"#;

#[test]
fn worker_roundtrip_preserves_shared_literal_comparisons() {
    let (db, file) = program(SOURCE.into());
    let bundle = fai_driver::build_run_bundle(&db, file).bundle.unwrap();
    let bytes = serde_json::to_vec(&bundle).unwrap();
    let bundle = fai_driver::bundle_from_slice(&bytes).unwrap();
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    rt::capture_start();
    let code = fai_driver::jit_run_bundle(&bundle);
    assert_eq!((code, rt::capture_take()), (0, "once\nok\n".into()));
}

#[test]
fn native_comparisons_read_both_ends_of_shared_text() {
    let (db, file) = program(SOURCE.into());
    let dir = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(dir.path().join("literal-eq")).unwrap();
    let build = fai_driver::build_native(&db, file, &path);
    assert!(build.ok, "{:?}", build.diagnostics);
    let output = std::process::Command::new(build.artifact.unwrap())
        .env("FAI_WORKERS", "2")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"once\nok\n");
}

mod proptests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]
        #[test]
        fn text_comparisons_agree_with_rust(
            literal in "[a-zA-Z0-9_λé🙂]{0,18}",
            other in "[a-zA-Z0-9_λé🙂]{0,18}",
            same in any::<bool>(),
        ) {
            check(&literal, if same { &literal } else { &other });
        }
    }
}
