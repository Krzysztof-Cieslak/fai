//! A benchmark runs the same installed compiler as a user. Keep source files
//! outside project scopes and check the selected installation before sampling.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use serde_json::Value;

/// One installation shared by the workloads in a benchmark process.
pub struct Compiler {
    client: PathBuf,
    info: Value,
    counters: bool,
}

fn command(client: &Path) -> Command {
    let mut cmd = Command::new(client);
    for key in [
        "FAI_TOOLCHAIN",
        "FAI_TOOLCHAIN_DISPATCHED",
        "FAI_TOOLCHAIN_PROBE",
        "FAI_REPORT_RSS",
        "FAI_REPORT_ALLOCATIONS",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

fn checked(cmd: &mut Command) -> Output {
    let out = cmd.output().unwrap_or_else(|e| panic!("running {cmd:?}: {e}"));
    assert!(
        out.status.success() && out.stderr.is_empty(),
        "{cmd:?} exited with {}\n{}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

/// Select only an explicit, complete kit. A launcher on PATH could dispatch
/// to a different version when the working directory changes.
pub fn installed() -> &'static Compiler {
    static COMPILER: OnceLock<Compiler> = OnceLock::new();
    COMPILER.get_or_init(|| {
        let path = std::env::var_os("FAI_BENCH_COMPILER")
            .or_else(|| std::env::var_os("FAI_BOOTSTRAP_TEST_CLIENT"))
            .expect("set FAI_BENCH_COMPILER to the verified installation's bin/fai");
        let client = PathBuf::from(path).canonicalize().expect("installed compiler");
        // The client verifies the component digests during activation.
        let info: Value =
            serde_json::from_slice(&checked(command(&client).arg("build-info")).stdout)
                .expect("compiler build-info");
        let root = client.parent().and_then(Path::parent).expect("kit root");
        let sdk: Value =
            serde_json::from_slice(&std::fs::read(root.join("sdk/manifest.json")).unwrap())
                .unwrap();
        assert!(
            info["schemaVersion"] == 1
                && info["selfHosted"].is_object()
                && info["toolBuildId"].is_string()
                && info["backendBuildId"] == info["toolBuildId"]
                && info["target"] == sdk["compiler"]["target"],
            "expected a self-hosted compiler: {info}"
        );
        if let Ok(id) = std::env::var("FAI_BENCH_BUILD_ID") {
            assert_eq!(info["toolBuildId"], id, "benchmark installation changed");
        }
        Compiler {
            client,
            info,
            counters: sdk["allocationCounters"].as_bool().expect("SDK counter mode"),
        }
    })
}

impl Compiler {
    /// Complete `build-info` of the tool used to produce the measured binary.
    pub fn info(&self) -> &Value {
        &self.info
    }

    /// Whether the linked runtime supports allocation windows.
    pub fn counters(&self) -> bool {
        self.counters
    }

    /// Reject instrumented compiler kits even if the benchmark harness itself
    /// was built in release mode.
    pub fn require_release(&self) {
        assert!(
            self.info["profile"] == "release"
                && self.info["debugAssertions"] == false
                && !self.counters,
            "timing and footprint measurements require an uninstrumented release installation"
        );
    }
}

/// A temporary standalone program. Its source outlives all requests.
pub struct Source {
    directory: tempfile::TempDir,
}

impl Source {
    /// Stage one exact UTF-8 input, outside any package under test.
    pub fn new(source: &str) -> Self {
        let directory = tempfile::tempdir().expect("temporary source directory");
        std::fs::write(directory.path().join("Main.fai"), source).expect("write benchmark source");
        Self { directory }
    }

    fn request(&self) -> Command {
        let mut cmd = command(&installed().client);
        cmd.current_dir(self.directory.path()).args(["--no-daemon", "--no-local", "--offline"]);
        cmd
    }

    /// Build once in untimed setup, requiring a newly created executable.
    pub fn build(&self, path: &Path) {
        let path = std::path::absolute(path).unwrap();
        assert!(!path.exists(), "benchmark output exists: {}", path.display());
        let out = checked(
            self.request().args(["--message-format=json", "build", "Main.fai", "--out"]).arg(&path),
        );
        let report: Value = serde_json::from_slice(&out.stdout).expect("Fai build report");
        assert!(
            report["schemaVersion"] == 1
                && report["ok"] == true
                && report["diagnostics"] == serde_json::json!([]),
            "unexpected build report: {report}"
        );
        let artifact = Path::new(report["artifact"].as_str().expect("build artifact"));
        assert!(path.is_file() && artifact.canonicalize().unwrap() == path.canonicalize().unwrap());
    }

    /// Run through the ordinary isolated JIT worker.
    pub fn run(&self, args: &[&str]) -> Output {
        checked(self.request().args(["run", "Main.fai", "--"]).args(args))
    }

    /// Validate the source with the installed formatter.
    pub fn check_format(&self) {
        checked(self.request().args(["fmt", "--check", "Main.fai"]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Compiler {
        Compiler {
            client: PathBuf::new(),
            info: serde_json::json!({"profile":"release", "debugAssertions":false}),
            counters: false,
        }
    }

    #[test]
    #[should_panic(expected = "uninstrumented")]
    fn reject_an_instrumented_release_runtime() {
        Compiler { counters: true, ..fixture() }.require_release();
    }

    #[test]
    #[should_panic(expected = "uninstrumented")]
    fn reject_an_assertion_enabled_compiler() {
        let mut compiler = fixture();
        compiler.info["debugAssertions"] = true.into();
        compiler.require_release();
    }
}
