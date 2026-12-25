//! The supervised `edit → fai test` loop, end to end through the real `fai`
//! binary and its per-workspace daemon — the latency a user actually feels:
//! client → warm daemon → build test plan → spawn worker subprocess(es) → JIT →
//! run → stream results back.
//!
//! Set `FAI_BENCH_COMPILER` to the absolute `bin/fai` path of a complete
//! installation and run `cargo bench -p fai-cli --bench test_loop`.

use std::cell::Cell;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use divan::Bencher;
use fai_corpus::{self as corpus, CorpusSpec};

fn main() {
    let output = Command::new(client()).arg("build-info").output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let info: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(info["selfHosted"].is_object(), "expected a self-hosted Fai installation");
    divan::main();
}

fn client() -> &'static PathBuf {
    static CLIENT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        let path = std::env::var_os("FAI_BENCH_COMPILER")
            .or_else(|| std::env::var_os("FAI_BOOTSTRAP_TEST_CLIENT"))
            .expect("set FAI_BENCH_COMPILER to the installed bin/fai");
        PathBuf::from(path).canonicalize().expect("installed compiler")
    })
}

/// Workspace sizes (leaf modules) the warm benches sweep.
const SIZES: &[usize] = &[10, 50, 200];
/// Smaller sizes for the cold baseline (each sample auto-spawns a fresh daemon
/// and checks + tests the whole workspace from scratch).
const COLD_SIZES: &[usize] = &[10, 50];

/// A short base directory for the daemon's Unix socket: macOS caps socket paths
/// at ~104 bytes and its default temp dir is long enough to overflow once the
/// per-workspace socket file is appended.
fn unique_socket_dir() -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let base = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
    base.join(format!("fai-rtb-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)))
}

fn unique(tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "fai-bench-{tag}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

/// An isolated on-disk workspace with its own daemon endpoint and cache. The
/// daemon auto-spawns on the first command and is stopped on drop.
struct Workspace {
    dir: PathBuf,
    runtime_dir: PathBuf,
    cache_dir: PathBuf,
}

impl Workspace {
    /// Writes the generated corpus to a fresh workspace (no daemon yet).
    fn new(spec: &CorpusSpec) -> Self {
        let dir = unique("ws");
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        // A focused test still needs the other modules of the library,
        // especially the shared Core dependency of each leaf.
        std::fs::write(
            dir.join("fai.toml"),
            "manifest-version = 1\n[package]\nname = 'workload'\nversion = '1.0.0'\n",
        )
        .unwrap();
        for (path, source) in corpus::generate(spec) {
            std::fs::write(src.join(path), source).unwrap();
        }
        Self { dir, runtime_dir: unique_socket_dir(), cache_dir: unique("cache") }
    }

    fn cmd(&self) -> Command {
        let mut command = Command::new(client());
        command
            .args(["--offline", "--no-local", "-C"])
            .arg(&self.dir)
            .env("FAI_RUNTIME_DIR", &self.runtime_dir)
            .env("FAI_CACHE_DIR", &self.cache_dir)
            .env("FAI_DAEMON_IDLE_TIMEOUT", "120");
        command
    }

    /// A failed command is never a timing sample.
    fn run(&self, args: &[&str]) -> Output {
        let result = self.cmd().args(args).output().unwrap();
        assert!(result.status.success(), "{args:?}: {result:?}");
        result
    }

    /// Overwrites a module's source on disk (the edit the daemon resyncs).
    fn write(&self, name: &str, source: &str) {
        std::fs::write(self.dir.join("src").join(name), source).unwrap();
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = self.cmd().args(["daemon", "stop"]).output();
        let _ = std::fs::remove_dir_all(&self.dir);
        let _ = std::fs::remove_dir_all(&self.cache_dir);
        let _ = std::fs::remove_dir_all(&self.runtime_dir);
    }
}

/// Starts the daemon and warms it through both `check` and `test`.
fn warmed(spec: &CorpusSpec) -> Workspace {
    let ws = Workspace::new(spec);
    let _ = ws.run(&["check"]); // auto-spawns the daemon and warms the front end
    let output = ws.run(&["--message-format=json", "test", "--count", "16", "--seed", "0"]);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["passed"], spec.modules * spec.contracts_per_module);
    ws
}

/// Sixteen pre-generated value-preserving edits to the middle module's public
/// body, cycled so each timed run is a genuine change the daemon must resync.
fn edits(spec: &CorpusSpec, modules: usize) -> Vec<String> {
    (0..16).map(|r| corpus::edit_public_body(spec, modules / 2, r + 1)).collect()
}

/// Cold: a fresh workspace each sample — the first `fai test` auto-spawns the
/// daemon and checks + tests everything from scratch.
#[divan::bench(args = COLD_SIZES)]
fn cold_test(bencher: Bencher, modules: usize) {
    let spec = CorpusSpec::with_modules_and_contracts(modules);
    bencher.with_inputs(|| Workspace::new(&spec)).bench_values(|ws| {
        divan::black_box(ws.run(&["test", "--count", "16", "--seed", "0"]));
        ws // dropped after timing → daemon stopped, dirs removed
    });
}

/// Warm, focused: edit the middle module's public body, then re-run only that
/// module's contracts through the warm daemon (`fai test src/M{n/2}.fai`).
#[divan::bench(args = SIZES)]
fn warm_edit_test_one_module(bencher: Bencher, modules: usize) {
    let spec = CorpusSpec::with_modules_and_contracts(modules);
    let ws = warmed(&spec);
    let target = format!("M{}.fai", modules / 2);
    let selection = format!("src/{target}");
    let probe =
        ws.run(&["--message-format=json", "test", &selection, "--count", "16", "--seed", "0"]);
    let report: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    assert_eq!(report["passed"], spec.contracts_per_module);
    let edits = edits(&spec, modules);
    let next = Cell::new(0usize);
    bencher.bench_local(|| {
        let edited = &edits[next.get() % edits.len()];
        next.set(next.get() + 1);
        ws.write(&target, edited);
        divan::black_box(ws.run(&["test", &selection, "--count", "16", "--seed", "0"]))
    });
}

/// Warm, whole-workspace: the same edit, but re-run every module's contracts
/// (`fai test`) through the warm daemon.
#[divan::bench(args = SIZES)]
fn warm_edit_test_all(bencher: Bencher, modules: usize) {
    let spec = CorpusSpec::with_modules_and_contracts(modules);
    let ws = warmed(&spec);
    let target = format!("M{}.fai", modules / 2);
    let edits = edits(&spec, modules);
    let next = Cell::new(0usize);
    bencher.bench_local(|| {
        let edited = &edits[next.get() % edits.len()];
        next.set(next.get() + 1);
        ws.write(&target, edited);
        divan::black_box(ws.run(&["test", "--count", "16", "--seed", "0"]))
    });
}
