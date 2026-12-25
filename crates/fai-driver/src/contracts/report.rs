//! Stream validated test events and frozen locations to the installed Fai renderer.

use std::io;

use fai_span::SpanResolver;
use serde::Serialize;

use super::{ContractEvent, ContractMeta, ContractStatus, TestOutcome};
use crate::candidate::Tool;

/// A single Fai renderer for a live stream. It starts on the first printed
/// result so a machine-readable invocation needs no display process.
#[derive(Default)]
pub struct TestDisplay(Option<Tool>);

// Captured test output and assertion details travel with the final report.
// They never have to be copied into an individual progress line.
fn event_label(event: &ContractEvent) -> serde_json::Value {
    serde_json::json!({
        "source":event.source, "ordinal":event.ordinal, "location":event.location,
        "symbol":event.symbol,"kind":event.kind,"status":event.status,"reason":event.reason
    })
}

impl TestDisplay {
    /// Format one completed test using its original source coordinates.
    pub fn line(&mut self, event: &ContractEvent, color: bool) -> io::Result<String> {
        if self.0.is_none() {
            self.0 = Some(Tool::start("test-output")?);
        }
        self.0.as_mut().expect("started test display").exchange(&serde_json::json!({
            "color":color, "event":event_label(event)
        }))
    }

    /// Require a complete stream with no trailing reports.
    pub fn finish(self) -> io::Result<()> {
        if let Some(tool) = self.0 {
            tool.finish()?;
        }
        Ok(())
    }
}

pub(super) fn machine(outcome: &TestOutcome, resolver: &dyn SpanResolver) -> io::Result<String> {
    #[derive(Serialize)]
    struct Batch<'a> {
        focused: bool,
        config: super::TestConfig,
        summary: &'a TestSummary,
        events: &'a [ContractEvent],
        diagnostics: Vec<fai_diagnostics::wire::DiagnosticWire>,
        ok: bool,
    }
    Tool::once(
        "test-json",
        &Batch {
            focused: outcome.focused,
            config: outcome.config,
            summary: &outcome.summary,
            events: &outcome.events,
            diagnostics: fai_diagnostics::wire::to_wire(&outcome.diagnostics, resolver),
            ok: outcome.ok,
        },
    )
}

pub(super) fn summary(
    outcome: &TestOutcome,
    resolver: &dyn SpanResolver,
    color: bool,
) -> io::Result<String> {
    let events = outcome.events.iter().map(event_label).collect::<Vec<_>>();
    Tool::once(
        "test-output",
        &serde_json::json!({
            "color":color, "run":{
                "config":outcome.config, "ok":outcome.ok, "focused":outcome.focused,
                "events":events, "summary":outcome.summary,
                "diagnostics":fai_diagnostics::wire::to_wire(&outcome.diagnostics, resolver)
            }
        }),
    )
}

fn span_key(span: fai_span::Span) -> String {
    format!("{}:{}:{}", span.source().raw(), span.start().raw(), span.end().raw())
}

pub(super) fn junit(
    metadata: &[ContractMeta],
    outcome: &TestOutcome,
    resolver: &dyn SpanResolver,
) -> io::Result<String> {
    let declarations: Vec<_> = metadata
        .iter()
        .map(|meta| {
            serde_json::json!({
                "source":meta.source, "location":meta.location, "kind":meta.kind.keyword(),
                "ordinal":meta.ordinal, "span":span_key(meta.span), "symbol":meta.symbol
            })
        })
        .collect();
    let issues: Vec<_> = outcome.diagnostics.iter().map(|issue| {
        let resolved = resolver.resolve(issue.primary);
        let path = resolved.as_ref().map_or("", |place| place.path.as_str());
        let point = resolved.as_ref().map(|place| super::ContractLocation {
            line: place.start.line, column: place.start.column,
        });
        serde_json::json!({
            "error":issue.severity == fai_diagnostics::Severity::Error, "code":issue.code.as_str(), "message":issue.message,
            "span":span_key(issue.primary), "location":point, "path":path, "start":issue.primary.start().raw(),
            "file":path.replace(std::path::MAIN_SEPARATOR, "/"),
            "diagnostic":fai_diagnostics::wire::diagnostic_to_wire(issue, resolver),
        })
    }).collect();
    Tool::once(
        "junit",
        &serde_json::json!({
            "config":outcome.config,"ok":outcome.ok,"focused":outcome.contracts_suppressed,
            "events":outcome.events,"metadata":declarations,"summary":outcome.summary,"diagnostics":issues
        }),
    )
}

/// A setup error must still produce an unsuccessful document if the
/// installed renderer itself failed to start.
#[must_use]
pub fn junit_error_report(message: &str) -> String {
    Tool::once("junit", &serde_json::json!({"preparation":message})).unwrap_or_else(|_| {
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<testsuites tests=\"1\" errors=\"1\" failures=\"0\" skipped=\"0\" time=\"0.000\">",
            "<testsuite name=\"fai test\" tests=\"1\" errors=\"1\" failures=\"0\" skipped=\"0\" time=\"0.000\">",
            "<testcase name=\"test run\" classname=\"fai\"><error type=\"tooling\" ",
            "message=\"test run could not complete\">The test renderer was unavailable; see compiler diagnostics.</error>",
            "</testcase></testsuite></testsuites>\n",
        ).to_owned()
    })
}

/// Disjoint contract outcomes; their sum equals `total`. Filtered contracts are
/// outside that total, and configured property trials are not execution counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestSummary {
    /// Selected named test cases.
    pub named: usize,
    /// Named tests reporting operation/fixture errors.
    pub errored: usize,
    /// Intentionally skipped tests.
    pub skipped: usize,
    /// Cases listed without running.
    pub listed: usize,
    /// Contracts selected for this run.
    pub total: usize,
    /// Selected example declarations.
    pub examples: usize,
    /// Selected property declarations.
    pub properties: usize,
    /// Contracts that held.
    pub passed: usize,
    /// Contracts that returned false.
    pub failed: usize,
    /// Contracts whose worker aborted.
    pub crashed: usize,
    /// Contracts whose worker exceeded its time limit.
    pub timed_out: usize,
    /// Contracts with unavailable generators or unsupported harnesses.
    pub not_run: usize,
    /// Runnable contracts not executed, for example because compilation failed.
    pub blocked: usize,
    /// Contracts in the selected files excluded by `--match`.
    pub filtered_out: usize,
    /// Monotonic wall time from plan preparation through execution, in milliseconds.
    pub elapsed_ms: u64,
}

impl TestSummary {
    pub(super) fn observe(&mut self, status: ContractStatus) {
        match status {
            ContractStatus::Passed => self.passed += 1,
            ContractStatus::Failed => self.failed += 1,
            ContractStatus::Crashed => self.crashed += 1,
            ContractStatus::TimedOut => self.timed_out += 1,
            ContractStatus::NotRun => self.not_run += 1,
            ContractStatus::Errored => self.errored += 1,
            ContractStatus::Skipped => self.skipped += 1,
            ContractStatus::Listed => self.listed += 1,
        }
    }
}
