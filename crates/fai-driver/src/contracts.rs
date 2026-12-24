//! Test configuration, event and result types shared with the CLI and daemon.

#[cfg(feature = "rust-reference")]
use fai_diagnostics::wire::{DiagnosticWire, to_wire};
use fai_diagnostics::{Diagnostic, DiagnosticCode};
use fai_span::Span;
#[cfg(feature = "rust-reference")]
use fai_span::SpanResolver;
use serde::{Deserialize, Serialize};
use std::time::Duration;

mod candidate;
#[cfg(feature = "rust-reference")]
mod junit;
mod named;
#[cfg(feature = "rust-reference")]
mod reference;
mod report;
pub use candidate::{CandidateProgress, CandidateRun, CandidateTests, prepare_candidate_tests};
#[cfg(feature = "rust-reference")]
pub use junit::render_junit;
pub use named::TestOptions;
#[cfg(feature = "rust-reference")]
pub use named::worker as named_suite_worker;
#[cfg(feature = "rust-reference")]
pub use reference::*;
#[cfg(feature = "rust-reference")]
pub use report::render_test_event_line;
pub use report::{TestDisplay, TestSummary, junit_error_report};

use fai_diagnostics::{CONTRACT_ABORTED, CONTRACT_FAILED, ContractKind};

/// Default wall-clock limit for a single supervised test-worker batch.
const DEFAULT_TEST_TIMEOUT_MS: u64 = 300_000;

/// Default wall-clock limit for `fai check`'s eager example evaluation. Shorter
/// than the test limit: the daemon holds the session lock while checking, so a
/// runaway example must not stall it for long (a timed-out example is dropped,
/// since `fai check` reports only definite failures — see the example runner).
const DEFAULT_CHECK_TIMEOUT_MS: u64 = 10_000;

/// Generator configuration for a `fai test` run (fixed defaults are deterministic).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestConfig {
    /// The initial PRNG seed.
    pub seed: i64,
    /// The configured random-trial limit per property (failures stop early).
    pub trials: i64,
    /// The maximum generation size.
    pub max_size: i64,
}

impl Default for TestConfig {
    fn default() -> Self {
        TestConfig { seed: 0, trials: 100, max_size: 100 }
    }
}

/// The status of a single contract in the JSON output and `$/testEvent` stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ContractStatus {
    /// The contract held.
    Passed,
    /// The contract did not hold (a failing example, or a `forall` counterexample).
    Failed,
    /// The body raised a runtime trap on a generated input (e.g. division by zero).
    Crashed,
    /// The contract did not finish within the time limit.
    TimedOut,
    /// The contract could not be exercised (an ungeneratable binder).
    NotRun,
    /// A named test returned an operation or fixture error.
    Errored,
    /// Intentionally ignored with an explicit reason.
    Skipped,
    /// Discovered for --list without execution.
    Listed,
}

/// The loader-controlled origin of a contract's source, independent of its path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ContractSourceOrigin {
    /// A workspace or editor-supplied source.
    User,
    /// A source embedded in the compiler's standard library.
    StandardLibrary,
}

/// A portable source key. Together with a file-local ordinal this identifies a
/// contract across filtering, worker restarts, and separate compiler processes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContractSource {
    /// The logical source path (workspace-relative for user files, `/` separators).
    pub file: String,
    /// Separates embedded sources from identically spelled user paths.
    pub origin: ContractSourceOrigin,
}

/// A per-contract result in the JSON output and the `$/testEvent` stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContractEvent {
    /// The declaration's source. Contracts use `(source, ordinal)` for identity;
    /// named tests instead use `id`, rooted in their selected suite binding.
    pub source: ContractSource,
    /// The contract's position among its file's contracts.
    pub ordinal: usize,
    /// One-based coordinates in the source revision compiled for this run.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub location: Option<ContractLocation>,
    /// The subject binding the contract describes (module-qualified), if any.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub symbol: Option<String>,
    /// `"example"` or `"forall"`.
    pub kind: String,
    /// The outcome.
    pub status: ContractStatus,
    /// The shrunk counterexample for a failing `forall` (binder names + values).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub counterexample: Option<String>,
    /// The PRNG seed the contract ran with.
    pub seed: i64,
    /// The configured trial limit, not the number of predicate evaluations.
    pub trials: i64,
    /// The maximum generation size the contract ran with.
    pub max_size: i64,
    /// Stable named-test identity (source, suite binding and exact name path).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub id: Option<String>,
    /// Stable package/suite identity, independent of database registration order.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub suite: Option<String>,
    /// Exact group/case name components for a named test.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub path: Vec<String>,
    /// Returned structured assertion or operation failures.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub failures: Vec<TestFailure>,
    /// An explicit skip reason.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub reason: Option<String>,
    /// Bounded captured test stdout/stderr.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub output: Option<String>,
}

/// An expectation failure or operation error reported by a named test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestFailure {
    /// `assertion` or `operation`.
    pub kind: String,
    /// Human-readable intent or error.
    pub message: String,
    /// Rendered expected value, if applicable.
    pub expected: String,
    /// Rendered actual value, if applicable.
    pub actual: String,
    /// Additional contextual messages.
    pub context: Vec<String>,
    /// Compiled source file for the assertion.
    pub file: String,
    /// One-based coordinates in that source.
    pub location: Option<ContractLocation>,
}

/// One-based source coordinates for a contract (Unicode-scalar columns).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractLocation {
    /// Line containing the contract declaration.
    pub line: u32,
    /// Column containing the contract declaration.
    pub column: u32,
}

/// The render-side metadata for one contract: everything needed to build its
/// diagnostics and event that the database-free worker does not carry.
#[derive(Debug, Clone)]
pub struct ContractMeta {
    /// The contract's portable source key.
    pub source: ContractSource,
    /// The contract's position among its file's contracts.
    pub ordinal: usize,
    /// `example` or `forall`.
    pub kind: ContractKind,
    /// The `forall` binder names, in order (empty for an `example`).
    pub binders: Vec<String>,
    /// The subject binding (module-qualified), if any.
    pub symbol: Option<String>,
    /// The contract's source span.
    pub span: Span,
    /// Coordinates captured from the same source revision as the harness.
    pub location: Option<ContractLocation>,
    /// The PRNG seed the contract runs with.
    pub seed: i64,
    /// The configured trial limit for this contract.
    pub trials: i64,
    /// The maximum generation size the contract runs with.
    pub max_size: i64,
}

/// The outcome of running one contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultStatus {
    /// The contract held.
    #[cfg(feature = "rust-reference")]
    Passed,
    /// The contract did not hold.
    #[cfg(feature = "rust-reference")]
    Failed,
    /// The body aborted at runtime (a trap) before producing a result.
    Crashed,
    /// The contract did not finish within the time limit.
    TimedOut,
}

/// The outcome of a `fai test` run.
#[derive(Debug, Clone)]
pub struct TestOutcome {
    /// Whether focus filtered the whole selected invocation.
    pub focused: bool,
    /// Contracts excluded by an active named focus selection.
    pub contracts_suppressed: bool,
    /// Total contracts considered.
    pub total: usize,
    /// Contracts that passed.
    pub passed: usize,
    /// Contracts that could not be run (ungeneratable binders / unsupported).
    pub not_run: usize,
    /// All diagnostics: type errors of selected files plus per-contract results.
    pub diagnostics: Vec<Diagnostic>,
    /// Per-contract results, in source order.
    pub events: Vec<ContractEvent>,
    /// Net change in the runtime's live-object count (should be 0).
    pub leaked: i64,
    /// The PRNG seed the run used.
    pub seed: i64,
    /// Generator settings, including the configured trial limit.
    pub config: TestConfig,
    /// Disjoint outcome counts and elapsed preparation/execution time.
    pub summary: TestSummary,
    /// Whether the run succeeded (no errors, nothing failed, no leak).
    pub ok: bool,
}

/// The JSON envelope for `fai test`.
#[cfg(feature = "rust-reference")]
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestOutput {
    /// Whether this was a focused run.
    pub focused: bool,
    /// Output schema version.
    pub schema_version: u32,
    /// Total contracts considered.
    pub total: usize,
    /// Contracts that passed.
    pub passed: usize,
    /// Contracts that could not be run.
    pub not_run: usize,
    /// The PRNG seed the run used.
    pub seed: i64,
    /// Generator settings; trials are a configured limit, not observed executions.
    pub config: TestConfig,
    /// Disjoint counts and elapsed time for the run.
    pub summary: TestSummary,
    /// Per-contract results, in source order.
    pub events: Vec<ContractEvent>,
    /// The run's diagnostics, in wire form.
    pub diagnostics: Vec<DiagnosticWire>,
    /// Whether the run succeeded.
    pub ok: bool,
}

#[cfg(feature = "rust-reference")]
impl TestOutcome {
    /// Builds the JSON wire envelope.
    #[must_use]
    pub fn to_output(&self, resolver: &dyn SpanResolver) -> TestOutput {
        TestOutput {
            schema_version: 2,
            focused: self.focused,
            total: self.total,
            passed: self.passed,
            not_run: self.not_run,
            seed: self.seed,
            config: self.config,
            summary: self.summary.clone(),
            events: self.events.clone(),
            diagnostics: to_wire(&self.diagnostics, resolver),
            ok: self.ok,
        }
    }
}

fn assertion_diagnostic(failure: &TestFailure, span: Span) -> Diagnostic {
    let code = if failure.kind == "assertion" {
        fai_diagnostics::NAMED_TEST_FAILED
    } else {
        fai_diagnostics::NAMED_TEST_ERROR
    };
    let mut help = failure.context.join("\n");
    if !failure.expected.is_empty() || !failure.actual.is_empty() {
        help.push_str(&format!("\nexpected: {}\nactual: {}", failure.expected, failure.actual));
    }
    let diagnostic = Diagnostic::error(code, failure.message.clone(), span);
    if help.is_empty() { diagnostic } else { diagnostic.with_help(help) }
}

/// The supervised-test wall-clock limit (`FAI_TEST_TIMEOUT_MS`, default 300s).
fn test_timeout() -> Duration {
    let ms = std::env::var("FAI_TEST_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_TEST_TIMEOUT_MS);
    Duration::from_millis(ms)
}

/// The eager-example-check wall-clock limit (`FAI_CHECK_TIMEOUT_MS`, default 10s).
pub(crate) fn check_timeout() -> Duration {
    let ms = std::env::var("FAI_CHECK_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_CHECK_TIMEOUT_MS);
    Duration::from_millis(ms)
}

/// Builds the `FAI6001` diagnostic for a failed contract.
fn failed_diagnostic(meta: &ContractMeta, counterexample: Option<&str>) -> Diagnostic {
    match meta.kind {
        ContractKind::Example => {
            Diagnostic::error(CONTRACT_FAILED, "this example does not hold".to_owned(), meta.span)
        }
        ContractKind::Forall => {
            let mut diag = Diagnostic::error(
                CONTRACT_FAILED,
                "this property does not hold".to_owned(),
                meta.span,
            );
            if let Some(ce) = counterexample {
                diag =
                    diag.with_help(format!("counterexample: {}", binding_str(&meta.binders, ce)));
            }
            diag
        }
    }
}

/// Builds the `FAI6003` diagnostic for a contract that aborted at runtime.
fn aborted_diagnostic(meta: &ContractMeta, status: ResultStatus) -> Diagnostic {
    let keyword = meta.kind.keyword();
    let (message, help) = match status {
        ResultStatus::TimedOut => (
            format!("this {keyword} did not finish within the time limit"),
            "it may loop forever on a generated input; each contract runs in isolation, so the \
             rest of the run continued",
        ),
        _ => (
            format!("this {keyword} aborted while running"),
            "a generated input drove the body into a runtime trap (e.g. integer division by \
             zero); each contract runs in isolation, so the rest of the run continued",
        ),
    };
    Diagnostic::error(CONTRACT_ABORTED, message, meta.span).with_help(help.to_owned())
}

/// Renders a counterexample binding: `n = 3` for one binder, `(a, b) = (1, 2)`
/// for several (the value `ce` is the generated tuple's rendering).
fn binding_str(binders: &[String], ce: &str) -> String {
    match binders {
        [one] => format!("{one} = {ce}"),
        many => format!("({}) = {ce}", many.join(", ")),
    }
}

/// Builds the "cannot be run" diagnostic for a contract, under `code` (usually
/// `FAI6002`, but a more specific code for a non-groundable type or an ambiguous
/// custom generator).
fn not_runnable_diagnostic(meta: &ContractMeta, reason: &str, code: DiagnosticCode) -> Diagnostic {
    Diagnostic::error(
        code,
        format!("this {} cannot be run: {reason}", meta.kind.keyword()),
        meta.span,
    )
}
