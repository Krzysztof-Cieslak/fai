//! Native workspace, process, and storage services for the Fai tools.
//!
//! The CLI, daemon and language server share [`Session`] and its source
//! registry. The host verifies the installation, resolves native coordinates
//! and transfers command facts to the Fai compiler and its report renderers.

#[cfg(test)]
#[path = "../build_identity.rs"]
mod build_identity;
pub mod candidate;
mod command;
mod contracts;
mod host;
mod manifest;
mod query;
mod session;
mod storage;
mod tool;
#[cfg(test)]
#[path = "../tool_identity.rs"]
mod tool_identity;

use camino::Utf8PathBuf;
pub use fai_db::{Db, SourceFile};
use fai_diagnostics::wire::{DiagnosticWire, to_wire};
use fai_diagnostics::{
    CodeInfo, Diagnostic, DiagnosticCode, SCHEMA_VERSION, Severity, render_human,
};
use fai_span::{ByteOffset, SourceId, Span, SpanResolver, TextRange};
use serde::Serialize;

pub use command::{
    CommandSpec, DirtyFile, EXIT_FAILURES, EXIT_INTERNAL, EXIT_OK, EXIT_WORKSPACE, OutputFormat,
    RenderOpts, Rendered, render_workspace_error, run_command,
};
pub use contracts::{
    CandidateProgress, CandidateRun, CandidateTests, ContractEvent, ContractLocation, ContractMeta,
    ContractSource, ContractSourceOrigin, ContractStatus, TestConfig, TestDisplay, TestFailure,
    TestOptions, TestOutcome, TestSummary, junit_error_report, prepare_candidate_tests,
};
pub use host::{BuildOutcome, BuildOutput};
pub use manifest::{MANIFEST_NAME, NativeDeps, read_native_manifest};
pub use query::{QueryRequest, QueryResult, run_query};
pub use session::{PreparedProjectUpdate, Session};
pub use storage::set_cache_dir;
mod packages;
mod publish;
mod solver;
mod toolchains;
pub use project::layout::source_layout;
pub use project::required_project_compiler;
pub use publish::{ApiChange, PublishOptions, PublishOutput, PublishedPackage, publish};
pub use solver::resolve_graph;
pub use toolchains::{InstalledCompiler, installed_compilers, register_compiler, select_compiler};
mod project;
pub use packages::{
    PackageChange, PackageCommand, PackageOutput, PackageSelection, init_package,
    run_package_command,
};
pub use project::{
    ProjectError, ProjectOptions, project_entry_path, project_entry_path_with_options,
    project_package_root, project_package_root_with_options,
};

/// Human-readable notice when personal package overrides are active.
pub const LOCAL_CONTEXT_NOTICE: &str = "using personal package overrides (local context)\n";
pub use tool::{BuildInfo, SelfHosted, TOOL_BUILD_ID, build_info, running_tool_id};

/// A command is not implemented yet.
pub const NOT_IMPLEMENTED: DiagnosticCode = DiagnosticCode::new("FAI0001");
/// A workspace or I/O error prevented the command from running.
pub const WORKSPACE_ERROR: DiagnosticCode = DiagnosticCode::new("FAI0002");
/// The linker failed while producing a native executable.
pub const LINK_FAILED: DiagnosticCode = DiagnosticCode::new("FAI0003");
/// The entry file has no `main` to build or run.
pub const NO_ENTRY_POINT: DiagnosticCode = DiagnosticCode::new("FAI0004");
/// The daemon could not be reached; the command ran in-process instead.
pub const DAEMON_UNAVAILABLE: DiagnosticCode = DiagnosticCode::new("FAI0005");
/// A `run` worker exceeded its time limit and was terminated.
pub const RUN_TIMEOUT: DiagnosticCode = DiagnosticCode::new("FAI0006");
/// The selected runtime value and main definition do not form a valid launch call.
pub const INVALID_ENTRY_POINT: DiagnosticCode = DiagnosticCode::new("FAI0007");
/// A submitted effectful command lost its result and cannot be safely replayed.
pub const INDETERMINATE_COMMAND: DiagnosticCode = DiagnosticCode::new("FAI0008");

/// Diagnostic codes owned by the tooling/driver layer (the `FAI0xxx` range).
pub const CODES: &[CodeInfo] = &[
    CodeInfo {
        code: NOT_IMPLEMENTED,
        title: "command not implemented",
        default_severity: Severity::Error,
        explanation: "The requested CLI command has no behavior in this build. It is a \
                      placeholder for a command that lands in a later release.",
    },
    CodeInfo {
        code: WORKSPACE_ERROR,
        title: "workspace or I/O error",
        default_severity: Severity::Error,
        explanation: "The workspace could not be read: the root is not a directory, a file \
                      could not be read, or a path was not valid UTF-8. Check the path passed \
                      to `-C`/the entry file and filesystem permissions.",
    },
    CodeInfo {
        code: LINK_FAILED,
        title: "linker failed",
        default_severity: Severity::Error,
        explanation: "The system linker returned an error while producing the native \
                      executable. The linker's own output accompanies this diagnostic; a \
                      missing toolchain or linker is the usual cause.",
    },
    CodeInfo {
        code: NO_ENTRY_POINT,
        title: "no entry point",
        default_severity: Severity::Error,
        explanation: "`fai build`/`fai run` need an entry file defining \
                      `public main : Runtime -> Unit`, but none was found.",
    },
    CodeInfo {
        code: DAEMON_UNAVAILABLE,
        title: "daemon unavailable; ran in-process",
        default_severity: Severity::Warning,
        explanation: "The per-workspace daemon could not be reached, so the command ran \
                      in-process (correct, just without the warm-cache speedup). Run \
                      `fai daemon status` to investigate, or pass `--no-daemon` to silence it.",
    },
    CodeInfo {
        code: RUN_TIMEOUT,
        title: "run timed out",
        default_severity: Severity::Error,
        explanation: "A program under `fai run` exceeded its wall-clock limit and was \
                      terminated (exit 124). Raise `FAI_RUN_TIMEOUT_MS` for a longer-running \
                       program.",
    },
    CodeInfo {
        code: INVALID_ENTRY_POINT,
        title: "invalid entry point or runtime",
        default_severity: Severity::Error,
        explanation: "The program launcher must be able to force the selected zero-argument \
                      runtime value and pass it to `main`, which must return `Unit`. Check the \
                      runtime builder's arity, its type against main's argument, and any \
                      unresolved record-offset evidence. Closed and row-polymorphic runtime \
                       records are supported when their field layout can be determined.",
    },
    CodeInfo {
        code: INDETERMINATE_COMMAND,
        title: "submitted command outcome is unknown",
        default_severity: Severity::Error,
        explanation: "The daemon connection failed after an effectful command may have been \
                      accepted. The command is not automatically restarted, because doing so \
                      could repeat program or filesystem side effects. Inspect its output and \
                      resulting state before choosing whether to run it again.",
    },
];

/// A workspace or I/O failure that prevents a command from running.
///
/// These are hard failures (exit code 3), distinct from in-band diagnostics.
#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    /// Located project/manifest diagnostics prepared before compiler inputs exist.
    #[error("{0}")]
    Project(#[from] Box<ProjectError>),
    /// An effectful request may have executed before its transport failed.
    #[error("command outcome is unknown ({0}); command was not restarted")]
    CommandOutcomeUnknown(String),
    /// An explicit command path is not a loaded source or existing workspace directory.
    #[error("no such Fai file or directory in workspace: {0}")]
    InvalidSelection(camino::Utf8PathBuf),
    /// The workspace root is missing or not a directory.
    #[error("workspace root is not a directory: {0}")]
    NotADirectory(camino::Utf8PathBuf),
    /// A filesystem error while reading the workspace.
    #[error("failed to read {path}: {source}")]
    Io {
        /// The path being read.
        path: camino::Utf8PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// A path under the workspace was not valid UTF-8.
    #[error("path is not valid UTF-8: {0}")]
    NonUtf8Path(String),
}

/// The outcome of running a command: its diagnostics and whether it succeeded.
///
/// Diagnostics are held in their in-memory form; rendering resolves spans via a
/// [`SpanResolver`] supplied by the caller.
#[derive(Debug, Clone)]
pub struct CommandResult {
    /// Diagnostics produced by the command.
    pub diagnostics: Vec<Diagnostic>,
    /// Whether the command completed without error diagnostics.
    pub ok: bool,
}

impl CommandResult {
    /// Builds the JSON wire envelope (`{ schemaVersion, diagnostics, ok }`).
    #[must_use]
    pub fn to_output(&self, resolver: &dyn SpanResolver) -> CommandOutput {
        CommandOutput {
            schema_version: SCHEMA_VERSION,
            diagnostics: to_wire(&self.diagnostics, resolver),
            ok: self.ok,
        }
    }

    /// Renders the diagnostics for human consumption.
    #[must_use]
    pub fn render_human(&self, resolver: &dyn SpanResolver, color: bool) -> String {
        display_diagnostics(&self.diagnostics, resolver, color)
    }
}

/// The JSON envelope for `fai check` and workspace failures (`docs/CLI.md` §5).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandOutput {
    /// Output schema version.
    pub schema_version: u32,
    /// The command's diagnostics, in wire form.
    pub diagnostics: Vec<DiagnosticWire>,
    /// Whether the command succeeded.
    pub ok: bool,
}

/// A span used by tooling-level diagnostics that have no source location. It
/// refers to no registered file, so resolvers report it as `<unknown>`.
pub(crate) fn tooling_span() -> Span {
    Span::new(SourceId::new(u32::MAX), TextRange::empty(ByteOffset::ZERO))
}

/// Runs a read `f` over a session snapshot, returning `None` if a concurrent
/// input mutation cancelled it mid-flight.
///
/// salsa cancels outstanding snapshots when an input is written: the in-flight
/// read unwinds with a cancellation payload, which this catches and reports as
/// `None` so the caller (the daemon) can retry against a fresh snapshot at the
/// new revision. Any other panic propagates unchanged. The closure is taken as
/// [`std::panic::UnwindSafe`] because a cancellation discards its work entirely —
/// the snapshot it reads is dropped and re-taken on retry, so no partially
/// observed state escapes; callers wrap the read in
/// [`std::panic::AssertUnwindSafe`].
pub fn catch_cancellation<T>(f: impl FnOnce() -> T + std::panic::UnwindSafe) -> Option<T> {
    fai_db::Cancelled::catch(f).ok()
}

/// Renders diagnostics to a human-readable string, for paths that report errors
/// outside the normal result envelope (e.g. a failed `run` image).
#[must_use]
pub fn render_diagnostics(diagnostics: &[Diagnostic], resolver: &dyn SpanResolver) -> String {
    display_diagnostics(diagnostics, resolver, false)
}

// These failures may precede workspace creation or concern the renderer
// itself. Keep a local diagnostic available when no tool can respond.
fn display_diagnostics(
    diagnostics: &[Diagnostic],
    resolver: &dyn SpanResolver,
    color: bool,
) -> String {
    if candidate::active()
        && !diagnostics.is_empty()
        && let Ok(text) = candidate::Tool::once(
            "diagnostics",
            &serde_json::json!({
                "color":color, "diagnostics":to_wire(diagnostics, resolver)
            }),
        )
    {
        return text;
    }
    render_human(diagnostics, resolver, color)
}

/// Builds a result describing a hard driver or interrupted-command error.
#[must_use]
pub fn error_result(error: &DriverError) -> CommandResult {
    let code = if matches!(error, DriverError::CommandOutcomeUnknown(_)) {
        INDETERMINATE_COMMAND
    } else {
        WORKSPACE_ERROR
    };
    let diagnostic = Diagnostic::error(code, error.to_string(), tooling_span());
    CommandResult { diagnostics: vec![diagnostic], ok: false }
}

/// Sorts diagnostics deterministically by (byte start, code).
pub(crate) fn sort_diagnostics(diagnostics: &mut [Diagnostic]) {
    diagnostics.sort_by(|a, b| {
        (a.primary.start().raw(), a.code.as_str()).cmp(&(b.primary.start().raw(), b.code.as_str()))
    });
}

/// Expands semantic validation to the selected packages' production dependencies.
/// Contract execution continues to use the original explicit source selection.
pub(crate) fn dependency_validation_files(db: &dyn Db, selected: &[SourceFile]) -> Vec<SourceFile> {
    use fai_db::{SourceOrigin, SourceRole};
    use std::collections::BTreeSet;
    let mut pending: Vec<_> = selected
        .iter()
        .filter_map(|file| match file.origin(db) {
            SourceOrigin::Package(id) => Some(id),
            _ => None,
        })
        .collect();
    if pending.is_empty() {
        return selected.to_vec();
    }
    let mut packages = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if !packages.insert(id) {
            continue;
        }
        if let Some(package) = fai_db::package_environment(db, id) {
            pending.extend(package.dependencies(db).values().copied());
            if selected.iter().any(|file| {
                file.origin(db) == SourceOrigin::Package(id)
                    && matches!(file.role(db), SourceRole::Test)
            }) {
                pending.extend(package.development(db).values().copied());
            }
        }
    }
    let mut files: Vec<_> = db.all_source_files().into_iter().filter(|file| selected.contains(file)
        || (matches!(file.role(db), SourceRole::Library) && matches!(file.origin(db), SourceOrigin::Package(id) if packages.contains(&id)))).collect();
    files.sort_by(|a, b| a.path(db).cmp(b.path(db)));
    files
}

/// One file's formatting outcome.
#[derive(Debug, Clone)]
pub struct FormattedFile {
    /// The file's workspace-relative path.
    pub path: Utf8PathBuf,
    /// The canonical text (only meaningful when the file parsed cleanly).
    pub formatted: String,
    /// Whether `formatted` differs from the file on disk.
    pub changed: bool,
}

/// The outcome of `fai fmt`: the per-file results and any diagnostics for files
/// that could not be formatted (parse errors).
#[derive(Debug, Clone)]
pub struct FmtResult {
    /// Files that parsed cleanly and were formatted.
    pub files: Vec<FormattedFile>,
    /// Diagnostics for files skipped because of parse errors.
    pub diagnostics: Vec<Diagnostic>,
}

impl FmtResult {
    /// The workspace-relative paths whose contents would change.
    #[must_use]
    pub fn changed_paths(&self) -> Vec<String> {
        self.files.iter().filter(|f| f.changed).map(|f| f.path.to_string()).collect()
    }

    /// Whether any file's formatting differs from disk.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        self.files.iter().any(|f| f.changed)
    }

    /// Whether any file could not be formatted because of an error.
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(|diag| diag.severity == Severity::Error)
    }

    /// Builds the JSON envelope (`{ schemaVersion, changed, diagnostics }`).
    #[must_use]
    pub fn to_output(&self, resolver: &dyn SpanResolver) -> FmtOutput {
        FmtOutput {
            schema_version: SCHEMA_VERSION,
            changed: self.changed_paths(),
            diagnostics: to_wire(&self.diagnostics, resolver),
        }
    }
}

/// The JSON envelope for `fai fmt` (`docs/CLI.md` §5, plus `diagnostics`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FmtOutput {
    /// Output schema version.
    pub schema_version: u32,
    /// Workspace-relative paths that changed (or would change under `--check`).
    pub changed: Vec<String>,
    /// Diagnostics for files that could not be formatted.
    pub diagnostics: Vec<DiagnosticWire>,
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn codes_are_well_formed() {
        for info in CODES {
            assert!(info.code.has_valid_format(), "bad code: {}", info.code);
        }
    }
}
