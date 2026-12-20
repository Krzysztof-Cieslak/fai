//! Refutable structural patterns share later arms without evaluating them early.

use std::sync::Mutex;

use fai_db::{Db, FaiDatabase, SourceFile};
use fai_runtime as rt;
use fai_syntax::Symbol;

static LOCK: Mutex<()> = Mutex::new(());

const SOURCE: &str = r#"module Main
type Packet = | Data (Option (String * Float)) (List Int) | End

let unpack value =
  match value with
  | Data (Some ("reading", n)) [0, i] -> Float.toInt n + i
  | Data (Some (key, n)) (first :: rest) -> String.length key + Float.toInt n + first + List.length rest
  | Data None _ -> 70
  | _ -> 80

let record r =
  match r with
  | { payload = [1, x, _], ok = true } as original -> x + List.length original.payload
  | { payload = y :: _, ok } -> if ok then y else 0 - y
  | _ -> -1

let lookup args =
  match args with
  | ["start"] -> 1
  | ["pause"] -> 2
  | ["resume"] -> 3
  | ["status"] -> 4
  | ["stop"] -> 5
  | ["quit"] -> 6
  | ["alias" | "other", value] -> String.length value
  | _ -> 0

public main : Runtime -> Unit / { Console, Concurrency }
let main r =
  let sample = Data (Some ("reading", 3.5)) [0, 4]
  let (a, b) = Async.parallel2 r.concurrency (fun _ -> unpack sample) (fun _ -> unpack (Data (Some ("reading", 3.5)) [0, 4, 9]))
  let shared = a = 7 && b = 12 && unpack sample = 7 && unpack (Data None []) = 70 && unpack End = 80
  let records = record { payload = [1, 2, 3], ok = true } = 5 && record { payload = [1, 2, 3], ok = false } = -1
  let results = List.map lookup [[], ["start"], ["stop"], ["quit"], ["start", "extra"], ["alias", "éλ"], ["other", "abc"], ["absent"]]
  r.console.writeLine (if shared && records && results = [0, 1, 5, 6, 0, 2, 3, 0] then "ok" else "wrong")
"#;

fn program(source: &str) -> (FaiDatabase, SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Main.fai".into(), source.into());
    let file = db.source_file(id).unwrap();
    (db, file)
}

#[test]
fn failures_select_only_the_first_matching_arm_in_a_worker() {
    let (db, file) = program(SOURCE);
    let bundle = fai_driver::build_run_bundle(&db, file).bundle.unwrap();
    let bytes = serde_json::to_vec(&bundle).unwrap();
    let bundle = fai_driver::bundle_from_slice(&bytes).unwrap();
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    rt::capture_start();
    let code = fai_driver::jit_run_bundle(&bundle);
    assert_eq!((code, rt::capture_take()), (0, "ok\n".into()));
}

#[test]
fn native_matching_preserves_aliases_niches_and_float_fields() {
    let (db, file) = program(SOURCE);
    let dir = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(dir.path().join("match")).unwrap();
    let build = fai_driver::build_native(&db, file, &path);
    assert!(build.ok, "{:?}", build.diagnostics);
    let output = std::process::Command::new(build.artifact.unwrap()).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"ok\n");
}

#[test]
fn the_scrutinee_runs_once_and_rejected_bodies_remain_lazy() {
    let source = r#"module Main
let input =
  let _ = stdConsole.writeLine "scrutinee"
  ["x", "y"]
public main : Runtime -> Unit / { Console }
let main r =
  match input with
  | ["x"] -> r.console.writeLine "wrong length"
  | ["x", "z"] -> r.console.writeLine "wrong tail"
  | ["x", value] -> r.console.writeLine value
  | _ -> r.console.writeLine (Int.toString (1 / 0))
"#;
    let (db, file) = program(source);
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    rt::capture_start();
    let result = fai_driver::jit_run_program(&db, file);
    let output = rt::capture_take();
    assert_eq!(
        (result.exit_code, output.as_str()),
        (0, "scrutinee\ny\n"),
        "{:?}",
        result.diagnostics
    );
}

#[test]
fn editing_a_nested_pattern_matches_clean_compilation() {
    let source = "module M\npublic f : List Int -> Int\nlet f xs = match xs with | [0, x] -> x | [1, x] -> x + 1 | _ -> 42\n";
    let edit = source.replace("[0, x]", "[0, x, _]");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edit)], &[("M.fai", source)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let name = Symbol::intern("f");
            (
                fai_core::pretty_def(&fai_core::core(db, file, name)),
                fai_core::pretty_def(&fai_rc::rc(db, file, name)),
                (*fai_driver::object_code(db, file, name, false)).clone(),
            )
        },
    );
}

mod proptests {
    use proptest::prelude::*;
    use proptest::test_runner::TestRunner;

    use super::*;

    #[test]
    fn overlapping_patterns_observe_source_order_and_preserve_full_width_fields() {
        let source = r#"module Main
public select : Int -> Int -> Int -> Int
let select a b c =
  match [a, b, c] with
  | [(0 | 1), x, 0] -> x
  | [0, _, y] -> y
  | [_, 2, z] -> z + 1
  | _ -> -1
public main : Runtime -> Unit
let main _ = ()
"#;
        let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (db, file) = program(source);
        let mut compiled = fai_driver::jit_compile(&db, file).unwrap();
        let select = compiled.function(Symbol::intern("select")).unwrap();
        let baseline = (rt::live_count(), rt::live_bytes());
        let field = || prop_oneof![0_i64..4, any::<i64>()];
        TestRunner::default()
            .run(&(field(), field(), field()), |(a, b, c)| {
                let expected = match (a, b, c) {
                    (0 | 1, x, 0) => x,
                    (0, _, y) => y,
                    (_, 2, z) => z.wrapping_add(1),
                    _ => -1,
                };
                let result = rt::apply(select, &[a, b, c].map(rt::make_int));
                let actual = rt::read_int(result);
                rt::fai_drop(result);
                prop_assert_eq!(actual, expected);
                prop_assert_eq!((rt::live_count(), rt::live_bytes()), baseline);
                Ok(())
            })
            .unwrap();
    }
}
