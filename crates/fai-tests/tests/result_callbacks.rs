//! Stack lifetime of local and loop-carried callbacks under register returns.

use fai_db::{Db, FaiDatabase, SourceFile};
use fai_syntax::Symbol;

const SOURCE: &str = include_str!("fixtures/ResultCallbacks.fai");

fn program() -> (FaiDatabase, SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("ResultCallbacks.fai".into(), SOURCE.into());
    let file = db.source_file(id).unwrap();
    assert!(fai_tests::check_source_diagnostics(&db, file).is_empty());
    (db, file)
}

#[track_caller]
fn retains_temporary(name: &str, marker: &str) {
    let (db, file) = program();
    let lowered = fai_rc::rc_emit(&db, file, Symbol::intern(name));
    let body = fai_core::pretty_def(&lowered);
    let (observed, on_stack, tagged, spread) = fai_test_cases::checked_value(
        &db,
        file,
        "stackCallback",
        name,
        (
            marker.to_owned(),
            body.contains(marker),
            fai_core::abi_of(&db, lowered.def).tagged_result().is_some(),
            body.contains("letmany") && body.contains("spread"),
        ),
    );
    assert_eq!(observed, marker);
    assert!(on_stack, "{body}");
    if cfg!(any(target_arch = "aarch64", target_arch = "x86_64")) {
        assert!(tagged, "{body}");
        assert!(spread, "{body}");
    }
}

#[test]
fn a_partial_in_the_stopping_branch_stays_on_the_stack() {
    retains_temporary("finish", "app stack @add");
}

#[test]
fn a_consumed_callback_stays_on_the_stack_before_a_recursive_step() {
    retains_temporary("each", "closure/stack");
}

#[test]
fn a_serialized_worker_reuses_the_frame_and_keeps_prior_callbacks() {
    let (db, file) = program();
    let built = fai_driver::build_run_bundle(&db, file);
    assert!(built.bundle.is_some(), "{:?}", built.diagnostics);
    let bytes = serde_json::to_vec(&built.bundle.unwrap()).unwrap();
    let bundle = fai_driver::bundle_from_slice(&bytes).unwrap();
    let live = (fai_runtime::live_count(), fai_runtime::live_bytes());
    fai_runtime::capture_start();
    let status = fai_driver::jit_run_bundle(&bundle);
    assert_eq!((status, fai_runtime::capture_take()), (0, "ok\n".into()));
    assert_eq!((fai_runtime::live_count(), fai_runtime::live_bytes()), live);
}

#[test]
fn native_loops_run_one_hundred_thousand_steps_with_two_workers() {
    let (db, file) = program();
    let dir = tempfile::tempdir().unwrap();
    let output = camino::Utf8PathBuf::from_path_buf(dir.path().join("callbacks")).unwrap();
    let built = fai_driver::build_native(&db, file, &output);
    assert!(built.ok, "{:?}", built.diagnostics);
    let result = std::process::Command::new(built.artifact.unwrap())
        .env("FAI_WORKERS", "2")
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(result.stdout, b"ok\n");
}
