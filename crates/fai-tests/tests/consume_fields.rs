//! Complete field extraction in concurrent code preserves owners across native boundaries.

use fai_db::{Db, FaiDatabase};
use fai_syntax::Symbol;
use object::{Object, ObjectSymbol};

const HELPERS: &str = r#"module Helpers
public type Box 'a = | Box 'a
public unpack : Box 'a -> 'a
let unpack value = match value with | Box x -> x
public pair : (String -> String -> String) -> (String * String) -> String
let pair f value = match value with | (a, b) -> f a b
public swap : (String * String) -> (String * String)
let swap value = match value with | (a, b) -> (b, a)
public partial : (String * String) -> String
let partial value = match value with | (a, _) -> a
public scalar : (Float * String) -> String
let scalar value = match value with | (a, b) -> if Float.toBits a = 0 then "" else b
public generic : ('a -> 'b -> 'a) -> ('a * 'b) -> 'a
let generic f value = match value with | (a, b) -> f a b
public intPair : (Int -> String -> String) -> (Int * String) -> String
let intPair f value = match value with | (a, b) -> f a b
public numbers : Int -> Int * Bool * Int
let numbers n =
  if n = 0 then numbers 1 else (n, n > 0, n - 1)
public readNumbers : Int -> Int
let readNumbers n =
  match numbers n with
  | (a, positive, b) -> if positive then a - b else b - a
public triple : (String -> String -> String -> String) -> (String * String * String) -> String
let triple f value = match value with | (a, b, c) -> f a b c
public mixed : (Int * String * Int) -> String
let mixed value = match value with | (a, b, c) -> if a + c = -1 then b else ""
public borrowed : (Int * String * Int) -> String
let borrowed value = match value with | (a, b, c) -> b ++ Int.toString (a + c)
public rotate : (Int * String * Int) -> (Int * String * Int)
let rotate value = match value with | (a, b, c) -> (c, b, a)
public eight : (String * String * String * String * String * String * String * String) -> String
let eight value = match value with | (a, b, c, d, e, f, g, h) -> if a = "" then h else a ++ b ++ c ++ d ++ e ++ f ++ g ++ h
public nine : (String * String * String * String * String * String * String * String * String) -> String
let nine value = match value with | (a, b, c, d, e, f, g, h, i) -> if a = "" then i else a ++ b ++ c ++ d ++ e ++ f ++ g ++ h ++ i
public partialTriple : (String * String * String) -> String
let partialTriple value = match value with | (a, _, c) -> if a = "" then a else c
public finalFloat : (String * Int * Float) -> String
let finalFloat value = match value with | (a, b, c) -> if b = Float.toBits c then a else ""
public type Row = | Empty | Small Int String | Complete Int String Int
public readRow : Row -> String
let readRow value =
  match value with
  | Empty -> ""
  | Small n label -> if n > 0 then label else ""
  | Complete a label b -> if a + b < 0 then label else ""
public keep : (String -> String -> String) -> (String * String) -> (String * String)
let keep f value =
  let (a, b) = value
  if f a b = "keep" then value else (b, a)
public unwrap : Option String -> String
let unwrap value = match value with | Some s -> s | None -> "empty"
"#;

const MAIN: &str = r#"module Main
let join a b = a ++ ":" ++ b
public main : Runtime -> Unit / { Concurrency, Console }
let main runtime =
  let c = runtime.concurrency
  let left = Int.toString 9223372036854775807
  let original = (left, "b")
  let (joined, swapped) = Async.parallel2 c (fun _ -> Helpers.pair join original) (fun _ -> Helpers.swap original)
  let alias = Helpers.pair join (left, left)
  let nan = Float.fromBits 9221120237041090626
  let f = Helpers.unpack (Helpers.Box nan)
  let g = Helpers.generic (fun a b -> a) (nan, "x")
  let int = Helpers.unpack (Helpers.Box 9223372036854775807)
  let handle = Helpers.unpack (Helpers.Box (c.channel 1))
  let sent = c.send handle 42
  let received = c.recv handle
  let strings = joined = left ++ ":b" && swapped = ("b", left) && original = (left, "b") && alias = left ++ ":" ++ left
  let raw = Float.toBits f = Float.toBits nan && Float.toBits g = Float.toBits nan && int = 9223372036854775807
  let ordinary = Helpers.partial original = left && Helpers.scalar (nan, "kept") = "kept" && Helpers.unwrap (Some left) = left && Helpers.unwrap None = "empty"
  let retained = Helpers.keep (fun _ _ -> "keep") original = original
  let hi = 9223372036854775807
  let lo = 0x8000000000000000
  let entry = (hi, left, lo)
  let (printed, rotated) = Async.parallel2 c (fun _ -> Helpers.mixed entry) (fun _ -> Helpers.rotate entry)
  let full = printed = left && rotated = (lo, left, hi) && entry = (hi, left, lo) && Helpers.borrowed entry = left ++ "-1"
  let unique = Helpers.rotate (lo, "n", 23) = (23, "n", lo)
  let numbers = Helpers.readNumbers hi = 1 && Helpers.readNumbers lo = -1
  let wide = Helpers.eight ("a", "b", "c", left, "e", "f", "g", left) = "abc" ++ left ++ "efg" ++ left
  let bigger = Helpers.nine ("1", "2", "3", "4", "5", "6", "7", "8", "9") = "123456789"
  let rows = Helpers.readRow (Helpers.Small hi "v") = "v" && Helpers.readRow (Helpers.Complete hi "w" lo) = "w"
  let fallback = Helpers.partialTriple ("a", left, "c") = "c" && Helpers.finalFloat (left, Float.toBits nan, nan) = left
  let passed = strings && raw && ordinary && retained && received = Some 42 && full && unique && numbers && wide && bigger && rows && fallback
  runtime.console.writeLine (if passed then "ok" else "wrong")
"#;

fn program() -> (FaiDatabase, fai_db::SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    db.add_source("Helpers.fai".into(), HELPERS.into());
    let id = db.add_source("Main.fai".into(), MAIN.into());
    let file = db.source_file(id).unwrap();
    (db, file)
}

fn uses_entry(name: &str, concurrent: bool, entry: &str) -> bool {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Helpers.fai".into(), HELPERS.into());
    let bytes =
        fai_driver::object_code(&db, db.source_file(id).unwrap(), Symbol::intern(name), concurrent);
    let object = object::File::parse(bytes.as_slice()).unwrap();
    object.symbols().any(|s| s.name().is_ok_and(|name| name.ends_with(entry)))
}

fn uses_take(name: &str, concurrent: bool) -> bool {
    uses_entry(name, concurrent, "fai_take_fields")
}

#[test]
fn rebuilding_a_pair_keeps_the_transfer_token() {
    assert!(uses_entry("swap", true, "fai_reset_fields"));
}

#[test]
fn a_uniform_constructor_payload_can_transfer() {
    assert!(uses_take("unpack", true));
}

#[test]
fn a_complete_pair_can_transfer() {
    assert!(uses_take("pair", true));
}

#[test]
fn a_partial_pair_still_releases_the_unselected_child() {
    assert!(!uses_take("partial", true));
}

#[test]
fn scalar_slot_layouts_remain_ordinary() {
    assert!(!uses_take("scalar", true));
}

#[test]
fn a_generic_structural_field_can_be_a_raw_float() {
    assert!(!uses_take("generic", true));
}

#[test]
fn a_retained_integer_field_transfers_as_a_uniform_word() {
    assert!(uses_take("intPair", true));
}

#[test]
fn scalar_reads_leave_full_width_integer_boxes_with_the_parent() {
    assert!(!uses_take("readNumbers", true));
}

#[test]
fn three_uniform_fields_can_transfer() {
    assert!(uses_take("triple", true));
}

#[test]
fn a_mixed_triple_transfers_its_integer_boxes() {
    assert!(uses_take("mixed", true));
}

#[test]
fn a_borrowed_triple_cannot_transfer_its_integer_boxes() {
    assert!(!uses_take("borrowed", true));
}

#[test]
fn reconstruction_gets_the_transferred_triple_token() {
    assert!(uses_entry("rotate", true, "fai_reset_fields"));
}

#[test]
fn eight_uniform_fields_can_transfer() {
    assert!(uses_take("eight", true));
}

#[test]
fn nine_uniform_fields_keep_ordinary_projections() {
    assert!(!uses_take("nine", true));
}

#[test]
fn skipping_a_middle_field_prevents_whole_parent_transfer() {
    assert!(!uses_take("partialTriple", true));
}

#[test]
fn a_final_float_slot_keeps_the_entire_group_ordinary() {
    assert!(!uses_take("finalFloat", true));
}

#[test]
fn a_mixed_arity_union_has_a_complete_transfer_on_its_widest_arm() {
    assert!(uses_take("readRow", true));
}

#[test]
fn a_surviving_parent_keeps_its_references() {
    assert!(!uses_take("keep", true));
}

#[test]
fn niche_options_have_no_parent_to_consume() {
    assert!(!uses_take("unwrap", true));
}

#[test]
fn nonconcurrent_code_retains_inline_field_moves() {
    assert!(!uses_take("pair", false));
}

#[test]
fn worker_roundtrip_preserves_shared_values_and_generic_fields() {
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
fn native_concurrent_transfers_preserve_shared_values_and_generic_fields() {
    let (db, file) = program();
    let dir = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(dir.path().join("fields")).unwrap();
    let built = fai_driver::build_native(&db, file, &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let result = std::process::Command::new(built.artifact.unwrap())
        .env("FAI_WORKERS", "2")
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(result.stdout, b"ok\n");
}

#[test]
fn changing_the_parent_layout_matches_clean_compilation() {
    let source = "module M\npublic unpack : { text : String } -> String\nlet unpack v = v.text\n";
    let edited = source.replace("{ text", "{ other : Float, text");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            (*fai_driver::object_code(
                db,
                db.source_file(files[0]).unwrap(),
                Symbol::intern("unpack"),
                true,
            ))
            .clone()
        },
    );
}

#[test]
fn a_comment_edit_preserves_the_consuming_object() {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Helpers.fai".into(), HELPERS.into());
    let file = db.source_file(id).unwrap();
    let name = Symbol::intern("pair");
    let before = fai_driver::object_code(&db, file, name, true);
    db.add_source("Helpers.fai".into(), format!("// moved\n{HELPERS}"));
    let after = fai_driver::object_code(&db, file, name, true);
    assert!(std::sync::Arc::ptr_eq(&before, &after));
}
