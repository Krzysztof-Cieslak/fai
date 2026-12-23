//! Convert checked Fai results to the shared public diagnostics and command
//! envelopes. Select, format and compile only the current session snapshot.

use std::collections::BTreeSet;
#[cfg(unix)]
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

use camino::Utf8Path;
use fai_db::{Db, SourceFile};
use fai_diagnostics::{Diagnostic, DiagnosticCode, Label, Severity, Suggestion};
use fai_span::{ByteOffset, Span, TextRange};
use serde::Deserialize;
use serde_json::Value;

use super::transport::{Request, Response, request};
use crate::{BuildOutcome, CommandResult, FmtResult, FormattedFile, NativeDeps, Session};

pub(crate) fn code(name: &str) -> Result<DiagnosticCode, String> {
    // Use the public catalog for the static spelling. An unknown code from
    // a mismatched compiler must never become a successful observation.
    static CATALOG: std::sync::LazyLock<BTreeSet<&'static str>> = std::sync::LazyLock::new(|| {
        include_str!("../../../../docs/ERROR_CODES.md")
            .lines()
            .filter_map(|line| line.strip_prefix("### ")?.split_once(" — ").map(|v| v.0))
            .filter(|text| DiagnosticCode::new(text).has_valid_format())
            .collect()
    });
    CATALOG
        .get(name)
        .map(|name| DiagnosticCode::new(name))
        .ok_or_else(|| format!("unknown compiler diagnostic {name}"))
}

/// Render nominal types without the non-source package and target prefixes.
pub(crate) fn display(text: &str) -> String {
    let mut value = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((left, right)) = rest.split_once('P') {
        value.push_str(left);
        if let Some((package, more)) = right.split_once('$')
            && package.len() == 64
            && package.bytes().all(|c| c.is_ascii_hexdigit())
            && let Some((role, suffix)) = more.split_once('$')
            && (matches!(role, "L" | "T")
                || role.strip_prefix('E').is_some_and(|key| {
                    key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit())
                }))
        {
            rest = suffix;
        } else {
            value.push('P');
            rest = right;
        }
    }
    value.push_str(rest);
    value
}

/// A label can name another input in the same immutable workspace snapshot.
#[derive(Deserialize)]
#[serde(untagged)]
enum Related {
    Local([u32; 2], String),
    Source(String, [u32; 2], String),
}

#[derive(Deserialize)]
pub(crate) struct Issue {
    pub path: String,
    pub code: String,
    pub message: String,
    pub span: [u32; 2],
    help: Option<String>,
    signature: Option<String>,
    #[serde(default)]
    related: Vec<Related>,
}

impl Issue {
    pub(crate) fn diagnostic(
        &self,
        primary: Span,
        text: &str,
        resolve: impl Fn(&str, [u32; 2]) -> Result<Span, String>,
    ) -> Result<Diagnostic, String> {
        let mut result = Diagnostic::error(code(&self.code)?, display(&self.message), primary);
        if let Some(help) = &self.help {
            result = result.with_help(display(help));
        }
        for label in &self.related {
            let (span, message) = match label {
                Related::Local([start, end], message) => {
                    if text.get(*start as usize..*end as usize).is_none() {
                        return Err("invalid related compiler span".into());
                    }
                    let range = TextRange::new(ByteOffset::new(*start), ByteOffset::new(*end));
                    (Span::new(primary.source(), range), message)
                }
                Related::Source(path, offsets, message) => (resolve(path, *offsets)?, message),
            };
            result = result.with_label(Label::new(span, message.clone()));
        }
        if let Some(signature) = &self.signature {
            let start = primary.start().to_usize();
            let end = primary.end().to_usize();
            let prefix = text
                .get(start..end)
                .and_then(|binding| binding.find("let"))
                .ok_or("missing binding in signature suggestion")?;
            let line = text[..start].rsplit('\n').next().unwrap_or("");
            let site = TextRange::new(primary.start(), ByteOffset::from_usize(start + prefix));
            let replacement = format!("{}\n{line}", display(signature));
            result = result
                .with_suggestion(Suggestion::new(Span::new(primary.source(), site), replacement));
        }
        Ok(result)
    }
}

impl Response {
    pub(super) fn file(&self, path: &str) -> Result<SourceFile, String> {
        self.sources.get(path).copied().ok_or_else(|| format!("unknown compiler input {path:?}"))
    }

    pub(super) fn span(
        &self,
        db: &dyn Db,
        path: &str,
        [start, end]: [u32; 2],
    ) -> Result<Span, String> {
        let file = self.file(path)?;
        let text = file.text(db);
        if start > end
            || !text.is_char_boundary(start as usize)
            || !text.is_char_boundary(end as usize)
        {
            return Err(format!("invalid compiler span {start}..{end} in {}", file.path(db)));
        }
        Ok(Span::new(file.source(db), TextRange::new(ByteOffset::new(start), ByteOffset::new(end))))
    }

    pub(super) fn diagnostics(&self, db: &dyn Db) -> Result<Vec<Diagnostic>, String> {
        let compilation = self.data.get("compilation").unwrap_or(&self.data);
        let issues: Vec<Issue> = serde_json::from_value(compilation["diagnostics"].clone())
            .map_err(|e| format!("invalid compiler diagnostics: {e}"))?;
        if compilation["ok"].as_bool() != Some(issues.is_empty()) {
            return Err("inconsistent compiler status".into());
        }
        let mut diagnostics = issues
            .into_iter()
            .map(|issue| {
                let unlocated = (issue.code == crate::NO_ENTRY_POINT.as_str()
                    && issue.path.is_empty())
                    || (issue.code.starts_with("FAI7") && !self.sources.contains_key(&issue.path));
                let span = if unlocated && issue.span == [0, 0] {
                    crate::tooling_span()
                } else {
                    self.span(db, &issue.path, issue.span)?
                };
                let text = db.source_file(span.source()).map_or("", |file| file.text(db).as_str());
                issue.diagnostic(span, text, |path, offsets| self.span(db, path, offsets))
            })
            .collect::<Result<Vec<_>, String>>()?;
        if let Some(raw) = compilation.get("warnings") {
            let warnings: Vec<Issue> = serde_json::from_value(raw.clone())
                .map_err(|e| format!("invalid compiler warnings: {e}"))?;
            for issue in warnings {
                diagnostics.push(warning(
                    &issue.code,
                    &issue.message,
                    self.span(db, &issue.path, issue.span)?,
                )?);
            }
        }
        crate::sort_diagnostics(&mut diagnostics);
        Ok(diagnostics)
    }
}

pub(crate) fn warning(name: &str, message: &str, span: Span) -> Result<Diagnostic, String> {
    let code = [DiagnosticCode::new("FAI2010"), fai_diagnostics::DISCARDED_TEST_CHECK]
        .into_iter()
        .find(|code| code.as_str() == name)
        .ok_or_else(|| format!("unexpected compiler warning {name}"))?;
    Ok(Diagnostic::warning(code, display(message), span))
}

pub(crate) fn has_errors(diagnostics: &[Diagnostic]) -> bool {
    diagnostics.iter().any(|d| d.severity == Severity::Error)
}

pub(super) fn failure(problem: String) -> Diagnostic {
    Diagnostic::error(crate::WORKSPACE_ERROR, problem, crate::tooling_span())
}

fn result(observation: Result<Vec<Diagnostic>, String>) -> CommandResult {
    let mut diagnostics = observation.unwrap_or_else(|message| vec![failure(message)]);
    crate::sort_diagnostics(&mut diagnostics);
    CommandResult { ok: !has_errors(&diagnostics), diagnostics }
}

fn collect_check(
    session: &Session,
    files: &[SourceFile],
    examples: bool,
) -> Result<Vec<Diagnostic>, String> {
    let mut selected = Request::new(if examples { "tests" } else { "check" }, files);
    let args = [
        "--examples".to_owned(),
        "--timeout-ms".to_owned(),
        crate::contracts::check_timeout().as_millis().clamp(1, i32::MAX as u128).to_string(),
    ];
    let native;
    if examples {
        selected.args = &args;
        native = test_dependencies(session, files)?;
        selected.native = Some(&native);
    }
    let reply = request(session, selected)?;
    let mut diagnostics = reply.diagnostics(session.db())?;
    if examples {
        let mut succeeded = !has_errors(&diagnostics);
        for case in reply.data["results"].as_array().ok_or("missing example results")? {
            if case["status"] == "failed" {
                succeeded = false;
                if case["code"] != "FAI6001" {
                    continue;
                }
                let path = case["path"].as_str().ok_or("missing example path")?;
                let span =
                    serde_json::from_value(case["span"].clone()).map_err(|e| e.to_string())?;
                diagnostics.push(Diagnostic::error(
                    fai_diagnostics::CONTRACT_FAILED,
                    "this example does not hold",
                    reply.span(session.db(), path, span)?,
                ));
            }
        }
        if reply.data["ok"].as_bool() != Some(succeeded) {
            return Err("inconsistent example results".into());
        }
    }
    Ok(diagnostics)
}

pub(crate) fn test_dependencies(
    session: &Session,
    files: &[SourceFile],
) -> Result<NativeDeps, String> {
    let mut deps = NativeDeps::default();
    let mut seen = BTreeSet::new();
    for &file in files {
        let id = match file.origin(session.db()) {
            fai_db::SourceOrigin::Package(id) => Some(id),
            _ => None,
        };
        if seen.insert((id, matches!(file.role(session.db()), fai_db::SourceRole::Test))) {
            deps.append(&session.native_dependencies(file).map_err(|e| e.to_string())?);
        }
    }
    Ok(deps)
}

/// Check a snapshot with the Fai engine, optionally evaluating its selected examples.
pub fn check(session: &Session, files: &[SourceFile], examples: bool) -> CommandResult {
    result(collect_check(session, files, examples))
}

fn formatted(session: &Session, files: &[SourceFile]) -> Result<FmtResult, String> {
    let reply = request(session, Request::new("format", files))?;
    let db = session.db();
    let diagnostics = reply.diagnostics(db)?;
    let mut output = Vec::new();
    let mut seen = BTreeSet::new();
    for row in reply.data["files"].as_array().ok_or("no formatted files")? {
        let file = reply.file(row["path"].as_str().ok_or("missing formatting path")?)?;
        if !files.contains(&file) || !seen.insert(file.source(db)) {
            return Err("unexpected formatting source".into());
        }
        if let Some(text) = row["formatted"].as_str() {
            output.push(FormattedFile {
                path: file.path(db).into(),
                formatted: text.to_owned(),
                changed: file.text(db) != text,
            });
        } else if row.get("formatted") != Some(&Value::Null) || diagnostics.is_empty() {
            return Err("missing formatted text".into());
        }
    }
    if seen.len() != files.len() {
        return Err("missing formatting source".into());
    }
    Ok(FmtResult { files: output, diagnostics })
}

/// Format selected sources through the same Fai parser as compilation.
pub fn format(session: &Session, files: &[SourceFile]) -> FmtResult {
    formatted(session, files)
        .unwrap_or_else(|e| FmtResult { files: vec![], diagnostics: vec![failure(e)] })
}

pub(crate) fn library(session: &Session, files: &[SourceFile]) -> CommandResult {
    result(
        request(session, Request::new("objects", files))
            .and_then(|reply| reply.diagnostics(session.db())),
    )
}

fn publish(path: &Utf8Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("missing artifact directory")?;
    let mut staged = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    staged.write_all(bytes).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(staged.path(), fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }
    staged.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn build(
    session: &Session,
    file: SourceFile,
    out: &Utf8Path,
    deps: &NativeDeps,
) -> BuildOutcome {
    let mut selected = Request::new("build", std::slice::from_ref(&file));
    selected.entry = Some(file);
    selected.native = Some(deps);
    let path = if cfg!(windows) && out.extension().is_none() {
        out.with_extension("exe")
    } else {
        out.to_owned()
    };
    let built = request(session, selected).and_then(|reply| {
        let diagnostics = reply.diagnostics(session.db())?;
        if !has_errors(&diagnostics) {
            publish(&path, reply.product.as_deref().ok_or("missing compiler executable")?)?;
        }
        Ok(diagnostics)
    });
    let diagnostics = built
        .unwrap_or_else(|e| vec![Diagnostic::error(crate::LINK_FAILED, e, crate::tooling_span())]);
    let ok = !has_errors(&diagnostics);
    BuildOutcome { artifact: ok.then_some(path), diagnostics, ok }
}

/// Build the selected execution image, keeping its temporary file alive until
/// the native worker has exited. Its arguments are part of the image itself.
pub fn image(
    session: &Session,
    file: SourceFile,
    args: &[String],
) -> Result<tempfile::TempPath, String> {
    let deps = session.native_dependencies(file).map_err(|e| e.to_string())?;
    let mut selected = Request::new("image", std::slice::from_ref(&file));
    selected.entry = Some(file);
    selected.native = Some(&deps);
    selected.args = args;
    let reply = request(session, selected)?;
    let diagnostics = reply.diagnostics(session.db())?;
    if has_errors(&diagnostics) {
        return Err(crate::render_diagnostics(&diagnostics, &session.resolver()));
    }
    let mut temp = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    temp.write_all(reply.product.as_deref().ok_or("missing worker image")?)
        .map_err(|e| e.to_string())?;
    Ok(temp.into_temp_path())
}

/// The Fai JIT image contains the application's arguments. Only historical
/// bundles supply them on the command line to a separate entry in the host.
pub fn worker_command(path: &Path, _program_args: &[String]) -> std::io::Result<Command> {
    #[cfg(feature = "rust-reference")]
    if !super::active() {
        let mut command = Command::new(std::env::current_exe()?);
        command.arg("__run-worker").arg(path).arg("--").args(_program_args);
        return Ok(command);
    }
    let kit = super::current().ok_or_else(|| std::io::Error::other("no active Fai compiler"))?;
    let mut command = Command::new(&kit.adapter);
    command.arg("--jit").arg(path);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "rust-reference"))]
    #[test]
    fn a_missing_installation_cannot_launch_a_different_worker() {
        assert!(worker_command(Path::new("image"), &[]).is_err());
    }

    #[test]
    fn module_names_hide_private_package_keys() {
        let digest = "a".repeat(64);
        assert_eq!(
            display(&format!("Pair (P{digest}$L$Data.T) P{digest}$E{digest}$Main.T")),
            "Pair (Data.T) Main.T"
        );
    }

    #[test]
    fn ordinary_prelude_type_names_are_unmodified() {
        assert_eq!(display("Prelude.Option Path.Path"), "Prelude.Option Path.Path");
    }

    #[test]
    fn refuse_unknown_diagnostic_names() {
        assert!(code("unknown").is_err());
    }

    #[test]
    fn nested_signature_edit_uses_the_existing_indentation() {
        let text = "module A\n// λ\n  public let f n = n + 1";
        let start = text.find("public").unwrap();
        let range =
            TextRange::new(ByteOffset::from_usize(start), ByteOffset::from_usize(text.len()));
        let span = Span::new(fai_span::SourceId::new(4), range);
        let issue: Issue = serde_json::from_value(serde_json::json!({
            "path": "A", "code": "FAI3003", "span": [start, text.len()],
            "message": "missing signature", "signature": "public f : Int -> Int",
        }))
        .unwrap();
        let fix =
            issue.diagnostic(span, text, |_, _| unreachable!()).unwrap().suggestions.remove(0);
        assert_eq!(fix.replacement, "public f : Int -> Int\n  ");
        assert_eq!(&text[fix.span.start().to_usize()..fix.span.end().to_usize()], "public ");
    }

    #[test]
    fn invalid_related_span_does_not_produce_a_diagnostic() {
        let issue: Issue = serde_json::from_value(serde_json::json!({
            "path": "A", "code": "FAI3004", "span": [0, 0], "message": "mismatch",
            "related": [[[0, 1], "declared here"]],
        }))
        .unwrap();
        assert!(issue.diagnostic(crate::tooling_span(), "λ", |_, _| unreachable!()).is_err());
    }

    fn runtime_label() -> Issue {
        serde_json::from_value(serde_json::json!({
            "path": "A", "code": "FAI0007", "span": [0, 0], "message": "mismatch",
            "related": [["\0standard:Prelude", [4, 8], "runtime value selected here"]],
        }))
        .unwrap()
    }

    #[test]
    fn runtime_selection_uses_its_own_file_and_byte_coordinates() {
        let site = Span::new(
            fai_span::SourceId::new(3),
            TextRange::new(ByteOffset::new(4), ByteOffset::new(8)),
        );
        let result = runtime_label()
            .diagnostic(crate::tooling_span(), "", |path, offsets| {
                assert_eq!(path, "\0standard:Prelude");
                assert_eq!(offsets, [4, 8]);
                Ok(site)
            })
            .unwrap();
        assert_eq!(result.secondary, vec![Label::new(site, "runtime value selected here")]);
    }

    #[test]
    fn an_unknown_related_file_rejects_the_report() {
        let result = runtime_label()
            .diagnostic(crate::tooling_span(), "", |_, _| Err("absent input".into()));
        assert_eq!(result.unwrap_err(), "absent input");
    }

    #[test]
    fn warnings_do_not_block_execution() {
        let diagnostic = warning("FAI2010", "shadow", crate::tooling_span()).unwrap();
        assert!(result(Ok(vec![diagnostic])).ok);
    }

    #[test]
    fn a_discarded_check_keeps_its_location_and_warning_severity() {
        let span = crate::tooling_span();
        let diagnostic = warning("FAI6011", "unused check", span).unwrap();
        assert_eq!(diagnostic.code, fai_diagnostics::DISCARDED_TEST_CHECK);
        assert_eq!(diagnostic.severity, Severity::Warning);
        assert_eq!(diagnostic.primary, span);
        assert!(result(Ok(vec![diagnostic])).ok);
    }

    #[test]
    fn compiler_errors_cannot_be_downgraded_to_warnings() {
        assert!(warning("FAI3004", "mismatch", crate::tooling_span()).is_err());
    }
}
