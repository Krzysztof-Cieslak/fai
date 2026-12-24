//! Stream validated test events and frozen locations to the installed Fai renderer.

#[cfg(feature = "rust-reference")]
use std::fmt::Write as _;
use std::io;

#[cfg(feature = "rust-reference")]
use fai_diagnostics::render_human;
use fai_span::SpanResolver;
use serde::Serialize;

#[cfg(feature = "rust-reference")]
use super::ContractSourceOrigin;
#[cfg(feature = "rust-reference")]
use super::TestPlan;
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
    #[cfg(feature = "rust-reference")]
    if !crate::candidate::active() {
        return super::junit::junit_error_report(message);
    }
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
    #[cfg(feature = "rust-reference")]
    pub(super) fn from_run(plan: &TestPlan, events: &[ContractEvent]) -> Self {
        let examples = plan.example_count();
        let mut summary = Self {
            total: plan.total,
            examples,
            properties: plan.total - examples,
            blocked: plan.total.saturating_sub(events.len()),
            filtered_out: plan.filtered_out,
            elapsed_ms: u64::try_from(plan.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            ..Self::default()
        };
        for event in events {
            summary.observe(event.status);
        }
        summary
    }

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

#[cfg(feature = "rust-reference")]
impl TestPlan {
    fn example_count(&self) -> usize {
        self.runnable_meta
            .iter()
            .chain(self.not_runnable.iter().map(|(meta, _, _)| meta))
            .filter(|meta| meta.kind == fai_contracts::ContractKind::Example)
            .count()
    }

    /// Renders the selection and generator settings before execution starts.
    #[must_use]
    pub fn render_header(&self) -> String {
        header(
            self.suites.len(),
            self.total,
            self.example_count(),
            self.filtered_out,
            self.options.list,
            self.blocked,
            self.config,
        )
    }
}

#[cfg(feature = "rust-reference")]
fn header(
    suites: usize,
    total: usize,
    examples: usize,
    filtered: usize,
    list: bool,
    blocked: bool,
    config: super::TestConfig,
) -> String {
    if suites > 0 {
        return format!(
            "discovering {} named suite{}; {} contracts selected\n\n",
            suites,
            if suites == 1 { "" } else { "s" },
            total
        );
    }
    let properties = total - examples;
    let mut out = format!(
        "{} {} {} ({examples} {}, {properties} {})\n",
        if list {
            "listing"
        } else if blocked {
            "selected"
        } else {
            "running"
        },
        total,
        if total == 1 { "contract" } else { "contracts" },
        if examples == 1 { "example" } else { "examples" },
        if properties == 1 { "property" } else { "properties" },
    );
    if total > examples {
        let _ = writeln!(
            out,
            "seed: {}; trials per property: {}; max size: {}",
            config.seed, config.trials, config.max_size
        );
    }
    if total == 0 {
        out.push_str(if filtered > 0 {
            "no contracts matched the filter\n"
        } else {
            "no contracts found in the selected files\n"
        });
    }
    out.push('\n');
    out
}

#[cfg(feature = "rust-reference")]
fn styled(text: &str, codes: &str, color: bool) -> String {
    if color { format!("\x1b[{codes}m{text}\x1b[0m") } else { text.to_owned() }
}

/// Keep paths and labels on one line without stripping Unicode names.
#[cfg(feature = "rust-reference")]
fn printable(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_control() {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(feature = "rust-reference")]
fn label(event: &ContractEvent) -> String {
    let origin = match event.source.origin {
        ContractSourceOrigin::User => "",
        ContractSourceOrigin::StandardLibrary => "std:",
    };
    let file = printable(&event.source.file);
    let location = match event.location {
        Some(at) => format!("{origin}{file}:{}:{}", at.line, at.column),
        None => format!("{origin}{file}: #{}", event.ordinal + 1),
    };
    match &event.symbol {
        Some(symbol) => format!("{} [{}, {location}]", printable(symbol), printable(&event.kind)),
        None => format!("{} [{location}]", printable(&event.kind)),
    }
}

/// Renders one completed contract without repeating its detailed diagnostics.
/// The daemon and direct CLI paths share this live, line-oriented format.
#[must_use]
#[cfg(feature = "rust-reference")]
pub fn render_test_event_line(event: &ContractEvent, color: bool) -> String {
    let (status, codes) = match event.status {
        ContractStatus::Passed => ("ok", "32"),
        ContractStatus::Failed => ("FAILED", "1;31"),
        ContractStatus::Crashed => ("CRASHED", "1;31"),
        ContractStatus::TimedOut => ("TIMED OUT", "1;31"),
        ContractStatus::NotRun => ("NOT RUN", "33"),
        ContractStatus::Errored => ("ERROR", "1;31"),
        ContractStatus::Skipped => ("SKIPPED", "33"),
        ContractStatus::Listed => ("listed", "36"),
    };
    let reason = event
        .reason
        .as_deref()
        .map(|reason| format!(" ({})", printable(reason)))
        .unwrap_or_default();
    format!("test {} ... {}{reason}\n", label(event), styled(status, codes, color))
}

#[cfg(feature = "rust-reference")]
impl TestOutcome {
    /// Renders detailed failures followed by the authoritative run summary.
    #[must_use]
    pub fn render_human(&self, resolver: &dyn SpanResolver, color: bool) -> String {
        let mut out = String::new();
        if self.focused {
            out.push_str("\nFOCUSED RUN: unfocused tests and contracts were filtered out\n");
        }
        if !self.diagnostics.is_empty() {
            out.push_str("\nfailures:\n\n");
            out.push_str(&render_human(&self.diagnostics, resolver, color));
        }
        if self.events.iter().any(|event| {
            !matches!(
                event.status,
                ContractStatus::Passed | ContractStatus::Skipped | ContractStatus::Listed
            )
        }) {
            out.push_str("\nunsuccessful contracts:\n");
            for event in &self.events {
                if !matches!(
                    event.status,
                    ContractStatus::Passed | ContractStatus::Skipped | ContractStatus::Listed
                ) {
                    let _ = write!(out, "    {}", render_test_event_line(event, color));
                }
            }
        }
        if self.events.iter().any(|event| {
            event.kind == "forall"
                && matches!(
                    event.status,
                    ContractStatus::Failed | ContractStatus::Crashed | ContractStatus::TimedOut
                )
        }) {
            let _ = writeln!(
                out,
                "\nrerun with the same path/filter and --seed {} --count {} --max-size {}",
                self.config.seed, self.config.trials, self.config.max_size
            );
        }
        let summary = &self.summary;
        if summary.blocked > 0 {
            let _ = writeln!(out, "\n{} contracts blocked before execution", summary.blocked);
        }
        let status = styled(
            if self.ok { "ok" } else { "FAILED" },
            if self.ok { "32" } else { "1;31" },
            color,
        );
        let _ = write!(
            out,
            "\ntest result: {status}. {} passed; {} failed; {} crashed; {} timed out; {} not run",
            summary.passed, summary.failed, summary.crashed, summary.timed_out, summary.not_run
        );
        if summary.blocked > 0 {
            let _ = write!(out, "; {} blocked", summary.blocked);
        }
        if summary.errored > 0 {
            let _ = write!(out, "; {} errors", summary.errored);
        }
        if summary.skipped > 0 {
            let _ = write!(out, "; {} skipped", summary.skipped);
        }
        if summary.listed > 0 {
            let _ = write!(out, "; {} listed", summary.listed);
        }
        let _ = writeln!(
            out,
            "; {} filtered out; finished in {}.{:02}s",
            summary.filtered_out,
            summary.elapsed_ms / 1000,
            (summary.elapsed_ms % 1000) / 10
        );
        out
    }
}
