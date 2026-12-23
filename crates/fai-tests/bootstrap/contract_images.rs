//! Evaluate Fai-generated inline contract images inside the original Rust assertions.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use fai_clif_adapter::TestImage;
use fai_db::{Db, SourceFile};
use fai_runtime as rt;
use flate2::read::GzDecoder;
use reference::{ContractEvent, ContractStatus, TestConfig, TestOutcome};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{digest, fs, replay_file, sources, test_name};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Image {
    file: String,
    ordinal: usize,
    kind: String,
    subject: String,
    sha256: String,
}

fn run(directory: &Path, item: &Image, config: TestConfig) -> (ContractStatus, i64) {
    assert_eq!(item.sha256.len(), 64);
    assert!(item.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
    let file = directory.join(format!("{}.gz", item.sha256));
    assert!(fs::symlink_metadata(&file).unwrap().is_file());
    let mut bytes = Vec::new();
    GzDecoder::new(fs::File::open(file).unwrap()).take(64 << 20).read_to_end(&mut bytes).unwrap();
    assert_eq!(digest(&bytes), item.sha256);
    let args = [
        config.seed.to_string(),
        config.trials.to_string(),
        config.max_size.to_string(),
        item.subject.clone(),
        String::new(),
        item.subject.clone(),
    ];
    let before = (rt::live_count(), rt::live_bytes());
    let image = TestImage::prepare(&bytes).unwrap();
    rt::capture_start();
    let status = image.run_with_args(&args);
    let reply = rt::capture_take();
    let delta = rt::live_count() - before.0;
    assert_eq!(delta, 0, "unreleased objects in {}", item.subject);
    assert_eq!(rt::live_bytes(), before.1, "unreleased bytes in {}", item.subject);
    assert_eq!(status, 0, "{}: worker exited with {status}", item.subject);
    let result = if reply == "pass\nFAI-TEST:4" {
        ContractStatus::Passed
    } else {
        eprintln!("{} returned {reply:?}", item.subject);
        ContractStatus::Failed
    };
    (result, delta)
}

fn measured(
    db: &dyn Db,
    files: &[SourceFile],
    config: TestConfig,
    index: &Path,
) -> (TestOutcome, String) {
    // Use the reference's source coordinates and selection. No Rust
    // harness runs here. Every selected result comes from a Fai image.
    let selection = reference::build_test_plan(db, files, None, config);
    assert!(!selection.blocked && selection.not_runnable.is_empty());
    assert_eq!(selection.runnable_meta.len(), selection.total);
    // The in-process contract API counts only inline declarations. The
    // sample suite runs separately through both installed test clients.
    if !selection.suites.is_empty() {
        assert_eq!(test_name(), "contracts::full_corpus_report");
        assert_eq!(selection.suites.len(), 1);
        assert_eq!(files, &[selection.suites[0].file]);
        assert_eq!(files[0].path(db), "NamedTests.fai");
        assert_eq!(selection.total, 0);
    }
    let mut result = reference::assemble_outcome(&selection, &[]);
    let bytes = fs::read(index).unwrap();
    let items: Vec<Image> = serde_json::from_slice(&bytes).unwrap();
    let mut images = BTreeMap::new();
    for item in &items {
        assert!(images.insert((&item.file, item.ordinal), item).is_none());
    }
    assert_eq!(images.len(), selection.total);
    let directory = index.parent().unwrap();
    for meta in &selection.runnable_meta {
        let item = images.remove(&(&meta.source.file, meta.ordinal)).unwrap();
        assert_eq!(item.kind, meta.kind.keyword());
        assert_eq!(
            (meta.seed, meta.trials, meta.max_size),
            (config.seed, config.trials, config.max_size)
        );
        let (status, delta) = run(directory, item, config);
        result.leaked += delta;
        result.passed += usize::from(status == ContractStatus::Passed);
        result.events.push(ContractEvent {
            source: meta.source.clone(),
            ordinal: meta.ordinal,
            location: meta.location,
            symbol: meta.symbol.clone(),
            kind: item.kind.clone(),
            status,
            counterexample: None,
            seed: meta.seed,
            trials: meta.trials,
            max_size: meta.max_size,
            id: None,
            suite: None,
            path: Vec::new(),
            failures: Vec::new(),
            reason: None,
            output: None,
        });
    }
    assert!(images.is_empty());
    result.events.sort_by(|a, b| (&a.source, a.ordinal).cmp(&(&b.source, b.ordinal)));
    result.summary.blocked = result.total - result.events.len();
    result.summary.passed = result.passed;
    result.summary.failed = result.events.len() - result.passed;
    result.ok = !selection.blocked && result.passed == result.total && result.leaked == 0;
    (result, digest(&bytes))
}

pub(crate) fn test(
    db: &dyn Db,
    files: &[SourceFile],
    filter: Option<&str>,
    config: TestConfig,
) -> TestOutcome {
    if std::env::var_os("FAI_RETAINED_TEST").is_none() {
        return reference::test(db, files, filter, config);
    }
    assert!(filter.is_none());
    let mut input = sources(db, files[0], true);
    input["transport"] = json!("contracts");
    input["selected"] = json!(files.iter().map(|file| file.path(db).as_str()).collect::<Vec<_>>());
    input["config"] = json!(config);
    let (outcome, image) = match replay_file(&input, "json") {
        None => (reference::test(db, files, filter, config), None),
        Some(path) => {
            let (result, hash) = measured(db, files, config, &path);
            (result, Some(hash))
        }
    };
    let events: Vec<Value> = outcome
        .events
        .iter()
        .map(|e| json!([e.source.file, e.ordinal, e.kind, e.status, e.seed, e.trials, e.max_size]))
        .collect();
    let record = json!({
        "input": input, "test": test_name(), "image": image, "contracts": events, "ok": outcome.ok,
        "passed": outcome.passed, "total": outcome.total, "leaked": outcome.leaked,
        "notRun": outcome.not_run,
    });
    super::receipt(record);
    outcome
}
