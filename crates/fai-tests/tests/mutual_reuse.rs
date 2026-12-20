//! Flattened mutual recursion preserves ownership across members and native calls.

use fai_db::{Db, FaiDatabase};
use std::sync::Mutex;

static LOCK: Mutex<()> = Mutex::new(());
const SOURCE: &str = include_str!("fixtures/MutualReuse.fai");

const PADDING: &str = r#"module MutualReuse
let small n = if n <= 0 then 42 else wide (n - 1) "payload"
let wide n text = if text = "" then 0 else small n

public main : Runtime -> Unit / { Console }
let main rt = rt.console.writeLine (Int.toString (small 40000))
"#;

const SCHEDULED: &str = r#"module MutualReuse
let choose n k = if n <= 0 then k 40 else apply (n - 1) "payload" k
let apply n s k = if s = "" then 0 else choose n k
let add x = x + 2

public main : Runtime -> Unit / { Console, Concurrency }
let main rt =
  let c = rt.concurrency
  let answer = c.scope (fun ns -> c.await (c.spawn ns (fun _ -> choose 40000 add)))
  rt.console.writeLine (Int.toString answer)
"#;

const MIXED: &str = r#"module MutualReuse
let a n flag = if n <= 0 then 42 else if flag then b (n - 1) ("x", "y") else b n ("x", "z")
let b n pair = if n <= 0 then 42 else a (n - 1) (pair = ("x", "y"))

public main : Runtime -> Unit / { Console }
let main rt = rt.console.writeLine (Int.toString (a 40000 true))
"#;

const SHARED: &str = r#"module MutualReuse
let useInt n x = if n <= 0 then x else usePair n (x, x)
let usePair n pair =
  let (x, y) = pair
  if x <> y then 0 else skip n x 3.5
let skip n x scale = if scale > 0.0 then useInt (n - 1) x else 0

public main : Runtime -> Unit / { Console }
let main rt =
  let pair = (9223372036854775807, 9223372036854775807)
  let x = usePair 20000 pair
  rt.console.writeLine (if pair = (x, x) && x = 9223372036854775807 then "42" else "wrong")
"#;

const BORROWED: &str = r#"module MutualReuse
let even xs =
  match xs with
  | [] -> true
  | _ :: rest -> odd rest
let odd xs =
  match xs with
  | [] -> false
  | _ :: rest -> even rest

public main : Runtime -> Unit / { Console }
let main rt =
  let xs = List.range 0 4096
  let value = even xs
  rt.console.writeLine (if value && List.length xs = 4096 then "42" else "wrong")
"#;

const FLOAT: &str = r#"module MutualReuse
left : Int -> Float -> Int
let left n x = if n <= 0 then 42 else right (n - 1) x
right : Int -> Float -> Int
let right n x = if n <= 0 then 42 else left (n - 1) x

public main : Runtime -> Unit / { Console }
let main rt = rt.console.writeLine (Int.toString (left 40000 3.25))
"#;

fn program(src: &str) -> (FaiDatabase, fai_db::SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("MutualReuse.fai".into(), src.into());
    let file = db.source_file(id).unwrap();
    (db, file)
}

#[track_caller]
fn worker(src: &str) {
    let _guard = LOCK.lock().unwrap();
    let (db, file) = program(src);
    assert_eq!(fai_rc::mutual_groups(&db, file).groups.len(), 1);
    let bundle = fai_driver::build_run_bundle(&db, file).bundle.unwrap();
    let bundle = fai_driver::bundle_from_slice(&serde_json::to_vec(&bundle).unwrap()).unwrap();
    fai_runtime::capture_start();
    let code = fai_driver::jit_run_bundle(&bundle);
    let output = fai_runtime::capture_take();
    assert_eq!((code, output.as_str()), (0, "42\n"));
}

#[track_caller]
fn native(src: &str) {
    let (db, file) = program(src);
    assert_eq!(fai_rc::mutual_groups(&db, file).groups.len(), 1);
    let directory = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(directory.path().join("mutual-reuse")).unwrap();
    let built = fai_driver::build_native(&db, file, &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let output = std::process::Command::new(built.artifact.unwrap()).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"42\n");
}

#[test]
fn worker_bundle_can_enter_a_mutual_group_after_releasing_a_cell() {
    worker(SOURCE);
}

#[test]
fn native_program_can_enter_a_mutual_group_after_releasing_a_cell() {
    native(SOURCE);
}

#[test]
fn native_shorter_member_drops_padding_as_a_uniform_word() {
    native(PADDING);
}

#[test]
fn worker_shorter_member_drops_padding_as_a_uniform_word() {
    worker(PADDING);
}

#[test]
fn native_scheduled_member_distinguishes_callbacks_from_padding() {
    native(SCHEDULED);
}

#[test]
fn worker_scheduled_member_distinguishes_callbacks_from_padding() {
    worker(SCHEDULED);
}

#[test]
fn native_equal_arity_members_can_alternate_booleans_and_pairs() {
    native(MIXED);
}

#[test]
fn worker_equal_arity_members_can_alternate_booleans_and_pairs() {
    worker(MIXED);
}

#[test]
fn native_shared_pair_survives_a_three_way_cycle_with_full_width_integers() {
    native(SHARED);
}

#[test]
fn worker_shared_pair_survives_a_three_way_cycle_with_full_width_integers() {
    worker(SHARED);
}

#[test]
fn a_serialized_member_preserves_the_borrow_its_caller_expects() {
    let (db, file) = program(BORROWED);
    let name = fai_syntax::Symbol::intern("even");
    let signature = fai_rc::borrow_signature(&db, file, name);
    assert_eq!(signature.0, vec![true]);
    let bundle = fai_driver::build_run_bundle(&db, file).bundle.unwrap();
    let wrapper = bundle.defs.iter().find(|def| def.id.name == "even").unwrap();
    assert_eq!(wrapper.entry_borrowed, signature.0);
}

#[test]
fn native_member_preserves_the_callers_borrowed_list() {
    native(BORROWED);
}

#[test]
fn worker_member_preserves_the_callers_borrowed_list() {
    worker(BORROWED);
}

#[test]
fn native_wrapper_can_lend_a_float_to_the_combined_loop() {
    native(FLOAT);
}

#[test]
fn worker_wrapper_can_lend_a_float_to_the_combined_loop() {
    worker(FLOAT);
}

#[test]
fn changing_only_the_wider_members_parameter_layout_matches_clean_lowering() {
    let edited = PADDING.replace("\"payload\"", "(1, 2)").replace("\"\"", "(0, 0)");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", PADDING)], &[("M.fai", &edited)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let groups = fai_rc::mutual_groups(db, file);
            let group = &groups.groups[0];
            let combined = fai_rc::combined_lowered(db, file, group);
            fai_rc::rc_lowered(db, &combined, &fai_rc::BorrowSig(vec![false; group.arity]))
        },
    );
}

#[test]
fn changing_mutual_group_membership_matches_clean_reuse_signatures() {
    let changed = SOURCE.replace(
        "let left n = if n <= 0 then Cell 11 31 else right (n - 1)",
        "let left n =\n  if n <= 0 then Cell 11 31 else\n    let Cell a b = right (n - 1)\n    Cell b a",
    );
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", SOURCE)], &[("M.fai", &changed)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let name = fai_syntax::Symbol::intern("left");
            (fai_rc::reuse_signature(db, file, name), (*fai_rc::rc_emit(db, file, name)).clone())
        },
    );
}
