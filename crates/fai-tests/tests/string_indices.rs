//! String-index ownership through the native and database-free worker paths.

use fai_db::{Db, FaiDatabase};

const SOURCE: &str = r#"module Main
apply : ('a -> 'b) -> 'a -> 'b
let apply f x = f x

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
  let ok = uniform input 0x8000000000000000 9223372036854775807 && part = "é🙂" && Bytes.toList payload = [255]
  r.console.writeLine (if ok && a = "abc" && b = "abc" && c = "abc" && d = "" then "ok" else "wrong")
"#;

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
