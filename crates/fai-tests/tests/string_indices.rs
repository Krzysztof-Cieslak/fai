//! String-index ownership through the native and database-free worker paths.

use fai_db::{Db, FaiDatabase};
use fai_syntax::Symbol;

const SOURCE: &str = r#"module Main
apply : ('a -> 'b) -> 'a -> 'b
let apply f x = f x

twice : (Bytes -> Bytes) -> Bytes -> Bytes
let twice f bytes = f (f bytes)

transfers : String -> Bool
let transfers text =
  let bytes = Bytes.fromString text
  let prefix = Bytes.slice 0 1 bytes
  let full = Bytes.slice 0x8000000000000000 9223372036854775807 bytes
  let suffix = Bytes.slice 1 3 full
  let copy = twice (Bytes.slice 0 9223372036854775807) (Bytes.fromString text)
  let empty = Bytes.slice 2 0 (Bytes.fromString text)
  Bytes.concat prefix suffix = copy && Bytes.isEmpty empty

uniform : { text : String, bytes : Bytes | 'r } -> Int -> Int -> Bool
let uniform input lo hi =
  let a = String.take hi input.text
  let b = String.drop lo input.text
  let c = String.substring 0 hi input.text
  let d = String.substring hi 1 input.text
  let bytes = Bytes.slice lo hi input.bytes
  a = "abc" && b = "abc" && c = "abc" && d = "" && bytes = input.bytes && hi = 9223372036854775807 && lo = 0x8000000000000000

public main : Runtime -> Unit / { Console }
let main r =
  let input = { text = "abc", bytes = Bytes.fromList [0, 255], other = true }
  let a = String.take 9223372036854775807 "abc"
  let b = String.drop (-9223372036854775808) "abc"
  let c = String.substring 0 9223372036854775807 "abc"
  let d = String.substring 9223372036854775807 1 "abc"
  let part = apply (String.substring (-1) 3) "é🙂z"
  let payload = apply (Bytes.slice 1 9223372036854775807) input.bytes
  let ok = uniform input 0x8000000000000000 9223372036854775807 && part = "é🙂" && Bytes.toList payload = [255] && transfers "aé"
  r.console.writeLine (if ok && a = "abc" && b = "abc" && c = "abc" && d = "" then "ok" else "wrong")
"#;

#[test]
fn first_class_byte_slice_keeps_the_callers_transferred_owner() {
    let mut db = FaiDatabase::new();
    let file = fai_types::std_lib::load_std(&mut db)
        .into_iter()
        .filter_map(|id| db.source_file(id))
        .find(|file| file.path(&db).ends_with("/Bytes.fai"))
        .unwrap();
    let name = Symbol::intern("slice");
    let entry = fai_rc::rc(&db, file, name);
    let mask =
        fai_test_cases::embedded_value(&db, file, "borrow", "slice", entry.entry_borrowed.clone());
    assert_eq!(mask, [false, false, false]);
    let owned = fai_core::pretty_def(&entry).contains("bytesSliceOwned");
    assert!(fai_test_cases::embedded_value(&db, file, "consumingSlice", "slice", owned));
}

#[test]
fn byte_slicing_borrows_the_buffer_through_a_forwarding_module() {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    db.add_source(
        "Cut.fai".into(),
        "module Cut\npublic window : Int -> Int -> Bytes -> Bytes\nlet window i j b = Bytes.slice i j b\n".into(),
    );
    let id = db.add_source(
        "Main.fai".into(),
        "module Main\nlet forward bytes start finish = Cut.window start finish bytes\n".into(),
    );
    let file = db.source_file(id).unwrap();
    let name = Symbol::intern("forward");
    let actual = fai_rc::borrow_signature(&db, file, name).0;
    assert_eq!(
        fai_test_cases::checked_value(&db, file, "borrow", "forward", actual),
        [true, false, false]
    );
}

const EXTRACT: &str =
    "module Cut\npublic extract : Bytes -> Bytes\nlet extract b = Bytes.slice 1 3 b\n";
const CALL: &str =
    "module Caller\nlet append b =\n  let part = Cut.extract b\n  Bytes.concat b part\n";

#[test]
fn a_change_from_slicing_to_consuming_rebuilds_the_callers_ownership() {
    let consume = EXTRACT.replace("Bytes.slice 1 3 b", "b");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[
            &[("Cut.fai", EXTRACT), ("Caller.fai", CALL)],
            &[("Cut.fai", &consume), ("Caller.fai", CALL)],
            &[("Cut.fai", EXTRACT), ("Caller.fai", CALL)],
        ],
        |db, ids| {
            let callee = db.source_file(ids[0]).unwrap();
            let caller = db.source_file(ids[1]).unwrap();
            let borrowed = fai_rc::borrow_signature(db, callee, Symbol::intern("extract"));
            assert_eq!(borrowed.0, [callee.text(db).contains("Bytes.slice")]);
            (*fai_driver::object_code(db, caller, Symbol::intern("append"), true)).clone()
        },
    );
}

#[test]
fn changing_the_window_keeps_the_callers_object_cached() {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    db.add_source("Cut.fai".into(), EXTRACT.into());
    let id = db.add_source("Caller.fai".into(), CALL.into());
    let caller = db.source_file(id).unwrap();
    let name = Symbol::intern("append");
    let before = fai_driver::object_code(&db, caller, name, true);
    db.enable_event_log();
    db.add_source("Cut.fai".into(), EXTRACT.replace("1 3", "2 4"));
    let after = fai_driver::object_code(&db, caller, name, true);
    assert_eq!(before, after);
    assert!(!db.take_events().iter().any(|event| event.contains("object_code")));
}

#[test]
fn native_string_indices_leave_no_live_boxes() {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Main.fai".into(), SOURCE.into());
    let temporary = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(temporary.path().join("indices")).unwrap();
    let built = fai_driver::build_native(&db, db.source_file(id).unwrap(), &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let output = std::process::Command::new(built.artifact.unwrap()).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"ok\n");
}

#[test]
fn worker_string_indices_leave_no_live_boxes() {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Main.fai".into(), SOURCE.into());
    let bundle = fai_driver::build_run_bundle(&db, db.source_file(id).unwrap()).bundle.unwrap();
    let bytes = serde_json::to_vec(&bundle).unwrap();
    let bundle = fai_driver::bundle_from_slice(&bytes).unwrap();
    fai_runtime::capture_start();
    let code = fai_driver::jit_run_bundle(&bundle);
    let output = fai_runtime::capture_take();
    assert_eq!((code, output.as_str()), (0, "ok\n"));
}
