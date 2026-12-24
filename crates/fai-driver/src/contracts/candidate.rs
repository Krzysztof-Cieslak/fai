//! Detached execution of the Fai compiler's test requests with the public
//! event, assertion, diagnostic and JUnit renderers.

use std::collections::BTreeMap;
use std::time::Instant;

use fai_db::SourceFile;
use fai_diagnostics::ContractKind;
use fai_diagnostics::Diagnostic;
use fai_span::{ByteOffset, SourceMap, Span, SpanResolver, TextRange};
use serde::Deserialize;

use super::named::{self, Termination};
use super::{
    ContractEvent, ContractLocation, ContractMeta, ContractSource, ContractSourceOrigin,
    ContractStatus, ResultStatus, TestConfig, TestFailure, TestOptions, TestOutcome, TestSummary,
};
use crate::candidate::operations::{Issue, code, has_errors, test_dependencies, warning};
use crate::candidate::transport::{Detached, Locations, Request, detach};
use crate::{DriverError, OutputFormat, RenderOpts, Rendered, Session};

/// Immutable test input with a leased process and coordinates from one revision.
pub struct CandidateTests {
    job: Detached,
    coordinates: Locations,
    config: TestConfig,
    started: Instant,
}

/// Progress from a running candidate suite. The public result is returned
/// only after checking the completed report against these streamed cases.
pub enum CandidateProgress<'a> {
    /// Initial selection and generator settings in the CLI's human format.
    Header(String),
    /// A completed leaf or contract, before starting the next one.
    Event(&'a ContractEvent),
}

/// A completed run can be rendered after the original workspace has changed.
pub struct CandidateRun {
    pub(crate) map: SourceMap,
    metadata: Vec<ContractMeta>,
    /// Public events and counts, including worker failures.
    pub outcome: TestOutcome,
}

/// Freeze the selected sources without executing a discovery or case body.
pub fn prepare_candidate_tests(
    session: &Session,
    files: &[SourceFile],
    filter: Option<&str>,
    config: TestConfig,
    options: TestOptions,
) -> Result<CandidateTests, DriverError> {
    let started = Instant::now();
    let mut args = vec![
        "--seed".into(),
        config.seed.to_string(),
        "--trials".into(),
        config.trials.to_string(),
        "--size".into(),
        config.max_size.to_string(),
        "--timeout-ms".into(),
        super::test_timeout().as_millis().clamp(1, i32::MAX as u128).to_string(),
        "--discovery-ms".into(),
        named::discovery_timeout().as_millis().clamp(1, i32::MAX as u128).to_string(),
        "--cleanup-ms".into(),
        named::cleanup_timeout().as_millis().min(i32::MAX as u128).to_string(),
    ];
    if let Some(pattern) = filter {
        args.extend(["--filter".into(), pattern.to_owned()]);
    }
    if options.list {
        args.push("--list".into());
    }
    if options.deny_focused {
        args.push("--deny-focused".into());
    }
    let deps = test_dependencies(session, files).map_err(crate::project::message_error)?;
    let mut request = Request::new("tests", files);
    request.events = true;
    request.args = &args;
    request.native = Some(&deps);
    let (job, coordinates) = detach(session, request).map_err(crate::project::message_error)?;
    Ok(CandidateTests { job, coordinates, config, started })
}

#[derive(Deserialize)]
struct Declaration {
    path: String,
    span: [u32; 2],
    ordinal: usize,
    kind: String,
    binders: Vec<String>,
    symbol: Option<String>,
}

#[derive(Deserialize)]
struct Header {
    blocked: bool,
    #[serde(rename = "suites")]
    _suites: usize,
    text: String,
    total: usize,
    examples: usize,
    filtered: usize,
    declarations: Vec<Declaration>,
    locations: BTreeMap<String, (String, [u32; 2])>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Update {
    Header(Header),
    Event(Box<Row>),
}

#[derive(Deserialize)]
struct Compilation {
    diagnostics: Vec<Issue>,
    warnings: Vec<Issue>,
    ok: bool,
}

#[derive(Deserialize)]
struct Row {
    path: String,
    span: [u32; 2],
    symbol: Option<String>,
    ordinal: usize,
    binders: Vec<String>,
    kind: String,
    suite: String,
    names: Vec<String>,
    source: String,
    failures: Vec<super::named::Issue>,
    termination: Option<Termination>,
    status: String,
    code: String,
    message: String,
    stdout: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    ok: bool,
    seed: i64,
    trials: i64,
    max_size: i64,
    focused: bool,
    filtered: usize,
    compilation: Compilation,
    locations: BTreeMap<String, (String, [u32; 2])>,
    results: Vec<Row>,
}

impl Locations {
    fn declaration(&self, entry: Declaration, config: TestConfig) -> Result<ContractMeta, String> {
        let span = self.span(&entry.path, entry.span)?;
        let (source, location) = self.resolve(span)?;
        let kind = match entry.kind.as_str() {
            "example" => ContractKind::Example,
            "forall" => ContractKind::Forall,
            _ => return Err("unexpected contract declaration".into()),
        };
        Ok(ContractMeta {
            source,
            ordinal: entry.ordinal,
            kind,
            binders: entry.binders,
            symbol: entry.symbol,
            span,
            location: Some(location),
            seed: config.seed,
            trials: config.trials,
            max_size: config.max_size,
        })
    }

    fn span(&self, key: &str, [start, end]: [u32; 2]) -> Result<Span, String> {
        let id = *self.keys.get(key).ok_or("unknown test input")?;
        let text = self.map.text(id).ok_or("missing test source")?;
        if start > end
            || !text.is_char_boundary(start as usize)
            || !text.is_char_boundary(end as usize)
        {
            return Err("invalid test source coordinates".into());
        }
        Ok(Span::new(id, TextRange::new(ByteOffset::new(start), ByteOffset::new(end))))
    }

    fn site(
        &self,
        sites: &BTreeMap<String, (String, [u32; 2])>,
        key: &str,
        fallback: Span,
    ) -> Result<Span, String> {
        if key.is_empty() {
            return Ok(fallback);
        }
        let (file, range) = sites.get(key).ok_or("unknown test location")?;
        self.span(file, *range)
    }

    fn resolve(&self, span: Span) -> Result<(ContractSource, ContractLocation), String> {
        let place = self.map.resolve(span).ok_or("missing test location")?;
        let file = place.path.as_str().replace(std::path::MAIN_SEPARATOR, "/");
        Ok((
            ContractSource { file, origin: ContractSourceOrigin::User },
            ContractLocation { line: place.start.line, column: place.start.column },
        ))
    }
}

fn status(row: &Row) -> Result<ContractStatus, String> {
    if let Some(termination) = row.termination {
        if row.status != "failed" || !matches!(row.code.as_str(), "FAI6003" | "FAI6010") {
            return Err("inconsistent test worker termination".into());
        }
        return Ok(match termination {
            Termination::Timeout => ContractStatus::TimedOut,
            Termination::Crash => ContractStatus::Crashed,
        });
    }
    match (row.status.as_str(), row.code.as_str()) {
        ("passed", "") => Ok(ContractStatus::Passed),
        ("listed", "") => Ok(ContractStatus::Listed),
        ("skipped", "") => Ok(ContractStatus::Skipped),
        ("failed", "FAI6001" | "FAI6009") => Ok(ContractStatus::Failed),
        ("failed", "FAI6002" | "FAI6005" | "FAI6006") => Ok(ContractStatus::NotRun),
        ("failed", "FAI6003") => Ok(ContractStatus::Crashed),
        ("failed", "FAI6010") => Ok(ContractStatus::Errored),
        _ => Err(format!("incompatible test outcome: {} {}", row.status, row.code)),
    }
}

struct Cases<'a> {
    inputs: &'a Locations,
    sites: &'a BTreeMap<String, (String, [u32; 2])>,
    config: TestConfig,
    metadata: Vec<ContractMeta>,
    events: Vec<ContractEvent>,
    diagnostics: Vec<Diagnostic>,
}

impl Cases<'_> {
    fn add(&mut self, mut row: Row) -> Result<(), String> {
        let root = self.inputs.span(&row.path, row.span)?;
        if matches!(row.code.as_str(), "FAI6007" | "FAI6008") {
            let message = match row.termination {
                None => row.message,
                Some(Termination::Timeout) => {
                    format!("could not discover test suite: TimedOut({:?}, [])", row.message)
                }
                Some(Termination::Crash) => {
                    format!("could not discover test suite: Crashed({:?})", row.message)
                }
            };
            self.diagnostics.push(Diagnostic::error(code(&row.code)?, message, root));
            return Ok(());
        }
        let status = status(&row)?;
        let span = self.inputs.site(self.sites, &row.source, root)?;
        let (source, location) = self.inputs.resolve(span)?;
        let mut event = ContractEvent {
            source: source.clone(),
            ordinal: row.ordinal,
            location: Some(location),
            symbol: row.symbol,
            kind: row.kind,
            status,
            counterexample: None,
            seed: self.config.seed,
            trials: self.config.trials,
            max_size: self.config.max_size,
            id: None,
            suite: None,
            path: vec![],
            failures: vec![],
            reason: None,
            output: (!row.stdout.is_empty()).then_some(row.stdout),
        };
        if event.kind == "case" {
            if let Some(termination) = row.termination {
                row.failures.push(termination.issue(&row.source, &row.message));
            }
            if row.names.is_empty() || row.names.iter().any(String::is_empty) {
                return Err("empty named test path".into());
            }
            let (root_source, _) = self.inputs.resolve(root)?;
            event.id = Some(super::named::identity(&root_source, &row.suite, &row.names));
            event.kind = "test".into();
            event.ordinal = 0;
            event.suite = Some(row.suite);
            event.symbol = Some(row.names.join("::"));
            event.path = row.names;
            if matches!(status, ContractStatus::Skipped | ContractStatus::Listed)
                && !row.message.is_empty()
            {
                event.reason = Some(row.message.clone());
            }
            for issue in row.failures {
                // An unsited fixture error belongs to the suite root. A
                // supervisor issue explicitly names the interrupted leaf.
                let at = self.inputs.site(self.sites, &issue.source, root)?;
                let (origin, location) = self.inputs.resolve(at)?;
                let failure = TestFailure {
                    kind: issue.kind,
                    message: issue.message,
                    expected: issue.expected,
                    actual: issue.actual,
                    context: issue.context,
                    file: origin.file,
                    location: Some(location),
                };
                self.diagnostics.push(super::assertion_diagnostic(&failure, at));
                event.failures.push(failure);
            }
            if !row.code.is_empty() && event.failures.is_empty() {
                self.diagnostics.push(Diagnostic::error(code(&row.code)?, row.message, span));
            }
        } else {
            let kind = match event.kind.as_str() {
                "example" => ContractKind::Example,
                "forall" => ContractKind::Forall,
                _ => return Err("unexpected contract kind".into()),
            };
            let meta = ContractMeta {
                source,
                ordinal: event.ordinal,
                kind,
                binders: row.binders,
                symbol: event.symbol.clone(),
                span,
                location: event.location,
                seed: event.seed,
                trials: event.trials,
                max_size: event.max_size,
            };
            match status {
                ContractStatus::Failed => {
                    let counterexample =
                        (kind == ContractKind::Forall).then_some(row.message.as_str());
                    event.counterexample =
                        counterexample.map(|text| super::binding_str(&meta.binders, text));
                    self.diagnostics.push(super::failed_diagnostic(&meta, counterexample));
                }
                ContractStatus::TimedOut => {
                    self.diagnostics.push(super::aborted_diagnostic(&meta, ResultStatus::TimedOut))
                }
                ContractStatus::Crashed => {
                    self.diagnostics.push(super::aborted_diagnostic(&meta, ResultStatus::Crashed))
                }
                ContractStatus::NotRun => self.diagnostics.push(super::not_runnable_diagnostic(
                    &meta,
                    &row.message,
                    code(&row.code)?,
                )),
                _ => {}
            }
            self.metadata.push(meta);
        }
        self.events.push(event);
        Ok(())
    }
}

impl CandidateTests {
    /// Execute once after dropping the database snapshot, even if a later edit
    /// arrives while a user test is running.
    pub fn execute(self) -> Result<CandidateRun, String> {
        self.execute_streamed(&mut |_| {})
    }

    /// Forward each completed case immediately, using the locations frozen
    /// before the first test started.
    pub fn execute_streamed(
        self,
        notify: &mut dyn FnMut(CandidateProgress<'_>),
    ) -> Result<CandidateRun, String> {
        let mut header: Option<Header> = None;
        let mut published = vec![];
        let data = self.job.execute(&mut |value| {
            let update: Update = serde_json::from_value(value).map_err(|e| e.to_string())?;
            match update {
                Update::Header(mut start) => {
                    if header.is_some()
                        || start.examples > start.total
                        || start.total != start.declarations.len()
                        || start.examples
                            != start.declarations.iter().filter(|d| d.kind == "example").count()
                    {
                        return Err("inconsistent test header".into());
                    }
                    notify(CandidateProgress::Header(std::mem::take(&mut start.text)));
                    header = Some(start);
                }
                Update::Event(row) => {
                    let start = header.as_ref().ok_or("test event before header")?;
                    let mut cases = Cases {
                        inputs: &self.coordinates,
                        sites: &start.locations,
                        config: self.config,
                        metadata: vec![],
                        events: vec![],
                        diagnostics: vec![],
                    };
                    cases.add(*row)?;
                    let event = cases.events.pop().ok_or("missing streamed event")?;
                    notify(CandidateProgress::Event(&event));
                    published.push(event);
                }
            }
            Ok(())
        })?;
        let header = header.ok_or("no test header")?;
        let report: Report = serde_json::from_value(data).map_err(|e| e.to_string())?;
        if report.seed != self.config.seed
            || report.trials != self.config.trials
            || report.max_size != self.config.max_size
            || report.compilation.ok != report.compilation.diagnostics.is_empty()
            || report.compilation.ok == header.blocked
            || report.locations != header.locations
            || (!report.compilation.ok && !report.results.is_empty())
        {
            return Err("inconsistent candidate test settings or execution".into());
        }
        let mut cases = Cases {
            inputs: &self.coordinates,
            sites: &report.locations,
            config: self.config,
            metadata: vec![],
            events: vec![],
            diagnostics: vec![],
        };
        for issue in report.compilation.diagnostics {
            let span = self.coordinates.span(&issue.path, issue.span)?;
            let text = self.coordinates.map.text(span.source()).ok_or("missing test input")?;
            cases
                .diagnostics
                .push(issue.diagnostic(span, text, |path, offsets| {
                    self.coordinates.span(path, offsets)
                })?);
        }
        for issue in report.compilation.warnings {
            let span = self.coordinates.span(&issue.path, issue.span)?;
            cases.diagnostics.push(warning(&issue.code, &issue.message, span)?);
        }
        crate::sort_diagnostics(&mut cases.diagnostics);
        let blocked = header.blocked
            || report.results.iter().any(|row| matches!(row.code.as_str(), "FAI6007" | "FAI6008"));
        for row in report.results {
            cases.add(row)?;
        }
        let Cases { mut metadata, events, diagnostics, .. } = cases;
        if events != published {
            return Err("streamed events differ from the final test report".into());
        }
        if blocked {
            if !events.is_empty() {
                return Err("blocked suite published a test result".into());
            }
            metadata = header
                .declarations
                .into_iter()
                .map(|d| self.coordinates.declaration(d, self.config))
                .collect::<Result<_, _>>()?;
        } else if !report.focused && metadata.len() != header.total {
            return Err("incomplete contract execution".into());
        }
        let mut summary = TestSummary {
            total: events.len() + if blocked { header.total } else { 0 },
            blocked: if blocked { header.total } else { 0 },
            examples: if blocked { header.examples } else { 0 },
            properties: if blocked { header.total - header.examples } else { 0 },
            filtered_out: if header.blocked { header.filtered } else { report.filtered },
            elapsed_ms: u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            ..TestSummary::default()
        };
        for event in &events {
            match event.kind.as_str() {
                "example" => summary.examples += 1,
                "forall" => summary.properties += 1,
                _ => summary.named += 1,
            }
            summary.observe(event.status);
        }
        if report.ok == has_errors(&diagnostics) {
            return Err("compiler and test report disagree".into());
        }
        let outcome = TestOutcome {
            focused: report.focused,
            contracts_suppressed: report.focused,
            total: summary.total,
            passed: summary.passed,
            not_run: summary.not_run,
            diagnostics,
            events,
            leaked: 0,
            seed: self.config.seed,
            config: self.config,
            summary,
            ok: report.ok,
        };
        Ok(CandidateRun { map: self.coordinates.map, metadata, outcome })
    }
}

impl CandidateRun {
    /// Render the shared JUnit format using the detached revision.
    pub fn junit(&self) -> std::io::Result<String> {
        super::report::junit(&self.metadata, &self.outcome, &self.map)
    }

    /// Render the public test schema or human report with stable coordinates.
    #[must_use]
    pub fn render(&self, options: RenderOpts) -> Rendered {
        let stdout = match options.format {
            OutputFormat::Json => {
                match serde_json::to_string_pretty(&self.outcome.to_output(&self.map)) {
                    Ok(json) => json + "\n",
                    Err(e) => {
                        return Rendered {
                            stdout: String::new(),
                            stderr: e.to_string(),
                            exit: crate::EXIT_INTERNAL,
                        };
                    }
                }
            }
            OutputFormat::Human => {
                match super::report::summary(&self.outcome, &self.map, options.color) {
                    Ok(text) => text,
                    Err(error) => {
                        return Rendered {
                            stdout: String::new(),
                            stderr: format!("cannot render completed test run: {error}\n"),
                            exit: crate::EXIT_INTERNAL,
                        };
                    }
                }
            }
        };
        Rendered { stdout, stderr: String::new(), exit: if self.outcome.ok { 0 } else { 1 } }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> Locations {
        let mut map = SourceMap::new();
        let id = map.add("tests/T.fai".into(), "module T\n// λ\nexample: false\n".to_owned());
        Locations { map, keys: BTreeMap::from([("t".to_owned(), id)]) }
    }

    fn worker_error() -> Row {
        serde_json::from_value(serde_json::json!({
            "path": "t", "span": [15, 29], "symbol": null, "ordinal": 0, "binders": [],
            "kind": "case", "suite": "T", "names": ["worker"], "source": "",
            "failures": [], "status": "failed", "code": "FAI6010",
            "message": "the application deadline timed out", "stdout": ""
        }))
        .unwrap()
    }

    #[test]
    fn a_user_message_about_deadlines_is_an_ordinary_error() {
        assert_eq!(status(&worker_error()).unwrap(), ContractStatus::Errored);
    }

    #[test]
    fn an_empty_hard_stop_response_is_still_a_timeout() {
        let mut row = worker_error();
        row.message.clear();
        row.termination = Some(Termination::Timeout);
        assert_eq!(status(&row).unwrap(), ContractStatus::TimedOut);
    }

    #[test]
    fn a_crash_retains_its_status_regardless_of_captured_text() {
        let mut row = worker_error();
        row.termination = Some(Termination::Crash);
        assert_eq!(status(&row).unwrap(), ContractStatus::Crashed);
    }

    #[test]
    fn a_worker_cannot_claim_both_success_and_termination() {
        let mut row = worker_error();
        row.termination = Some(Termination::Timeout);
        row.status = "passed".into();
        assert!(status(&row).is_err());
    }

    #[test]
    fn cleanup_and_timeout_can_have_different_source_locations() {
        let locations = input();
        let sites = BTreeMap::from([("leaf".to_owned(), ("t".to_owned(), [0, 8]))]);
        let mut cases = Cases {
            inputs: &locations,
            sites: &sites,
            config: TestConfig::default(),
            metadata: vec![],
            events: vec![],
            diagnostics: vec![],
        };
        let mut row = worker_error();
        row.source = "leaf".to_owned();
        row.termination = Some(Termination::Timeout);
        row.failures.push(named::Issue {
            source: String::new(),
            kind: "operation".to_owned(),
            expected: String::new(),
            actual: String::new(),
            message: "fixture cleanup: failed".to_owned(),
            context: vec![],
        });
        cases.add(row).unwrap();
        assert_eq!(cases.events[0].status, ContractStatus::TimedOut);
        assert_eq!(cases.diagnostics.len(), 2);
        assert_eq!(cases.diagnostics[0].primary, locations.span("t", [15, 29]).unwrap());
        assert_eq!(cases.diagnostics[1].primary, locations.span("t", [0, 8]).unwrap());
    }

    #[test]
    fn frozen_test_coordinates_count_unicode_scalars() {
        let locations = input();
        let span = locations.span("t", [15, 29]).unwrap();
        let (file, start) = locations.resolve(span).unwrap();
        assert_eq!((file.file.as_str(), start.line, start.column), ("tests/T.fai", 3, 1));
    }

    #[test]
    fn invalid_utf8_boundary_in_test_span_is_rejected() {
        assert!(input().span("t", [13, 14]).is_err());
    }

    #[test]
    fn undeclared_test_location_cannot_use_an_unrelated_file() {
        assert!(input().site(&BTreeMap::new(), "wrong", crate::tooling_span()).is_err());
    }

    #[test]
    fn absent_test_location_uses_the_selected_root() {
        let locations = input();
        let root = locations.span("t", [0, 8]).unwrap();
        assert_eq!(locations.site(&BTreeMap::new(), "", root).unwrap(), root);
    }
}
