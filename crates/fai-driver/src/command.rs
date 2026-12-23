//! Unified command execution: run a command against a [`Session`] and produce
//! the exact bytes a client should print.
//!
//! Both the in-process CLI and the daemon call [`run_command`], so warm
//! (daemon) output is identical to the one-shot (`--no-daemon`) path by
//! construction — there is a single rendering and I/O implementation. The result
//! is a [`Rendered`] (`stdout`, `stderr`, `exit`); any file I/O a command implies
//! (formatting in place, linking an artifact) is performed here, since whoever
//! runs the command (the client or the daemon) has workspace access.

use std::fmt::Write as _;

use camino::Utf8PathBuf;
use serde::{Deserialize, Serialize};

use crate::query::{QueryRequest, run_query};
use crate::session::Session;
use crate::{BuildOutcome, CommandResult, FmtResult, NativeDeps};

/// Success: no errors.
pub const EXIT_OK: i32 = 0;
/// The operation completed but reported failures.
pub const EXIT_FAILURES: i32 = 1;
/// Workspace/IO error.
pub const EXIT_WORKSPACE: i32 = 3;
/// Internal error (e.g. serialization).
pub const EXIT_INTERNAL: i32 = 4;

/// A client-declared changed file (the dirty-set fast path, CLI.md §7.5).
///
/// `content`, when present, is the authoritative already-written text (the daemon
/// uses it directly); otherwise the daemon re-reads `path` from disk. `hash` is
/// advisory. The CLI does not populate this; it exists for editor/LSP clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirtyFile {
    /// Workspace-relative path.
    pub path: String,
    /// Optional `blake3:<hex>` content hash (advisory).
    pub hash: Option<String>,
    /// Optional inline content (already written to disk).
    pub content: Option<String>,
}

/// The output format a command renders to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputFormat {
    /// Human-readable text.
    Human,
    /// Machine-readable JSON.
    Json,
}

/// Rendering options carried from the client (it knows its own terminal).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderOpts {
    /// The output format.
    pub format: OutputFormat,
    /// Whether to colorize human output.
    pub color: bool,
}

/// A command to run against a workspace session.
///
/// Paths are workspace-relative or absolute; the build output path is resolved by
/// the client before it is placed here (so the daemon writes to the right place
/// regardless of its working directory).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandSpec {
    /// Typecheck the selection (or the whole workspace).
    Check {
        /// File/dir to check; `None` = the whole workspace.
        path: Option<Utf8PathBuf>,
        /// Evaluate closed `example` contracts and report failures (`FAI6001`).
        /// `false` restores a pure type-check (`fai check --no-examples`).
        examples: bool,
    },
    /// Format the selection; `check` reports drift without writing.
    Fmt {
        /// File/dir to format; `None` = the whole workspace.
        path: Option<Utf8PathBuf>,
        /// Report-only: do not write changed files.
        check: bool,
    },
    /// Build a native executable from `path` to `out`.
    Build {
        /// The entry file.
        path: Utf8PathBuf,
        /// The output executable path (absolute, or resolved against the root).
        out: Utf8PathBuf,
        /// Optimize (accepted; no effect yet).
        release: bool,
    },
    /// A read-only code-intelligence query.
    Query(QueryRequest),
}

/// The bytes a command produced, plus its process exit code.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rendered {
    /// Bytes for the client's stdout.
    pub stdout: String,
    /// Bytes for the client's stderr.
    pub stderr: String,
    /// The process exit code.
    pub exit: i32,
}

/// Runs `spec` against `session` and renders the result to bytes.
#[must_use]
pub fn run_command(session: &Session, spec: &CommandSpec, opts: RenderOpts) -> Rendered {
    let mut rendered = match spec {
        CommandSpec::Check { path, examples } => {
            run_check(session, path.as_deref(), *examples, opts)
        }
        CommandSpec::Fmt { path, check } => run_fmt(session, path.as_deref(), *check, opts),
        CommandSpec::Build { path, out, release } => run_build(session, path, out, *release, opts),
        CommandSpec::Query(request) => run_query_command(session, request, opts),
    };
    if session.has_local_overrides() {
        rendered.stderr.insert_str(0, crate::LOCAL_CONTEXT_NOTICE);
    }
    for notice in session.package_notices().iter().rev() {
        rendered.stderr.insert_str(0, &format!("{notice}\n"));
    }
    rendered
}

/// Renders a hard workspace error using the common diagnostic envelope. Shared
/// by command execution and daemon test preparation.
#[must_use]
pub fn render_workspace_error(error: &crate::DriverError, opts: RenderOpts) -> Rendered {
    if let crate::DriverError::Project(error) = error {
        let stdout = match opts.format {
            OutputFormat::Human => error.human.clone(),
            OutputFormat::Json => match serde_json::to_string_pretty(&crate::CommandOutput {
                schema_version: fai_diagnostics::SCHEMA_VERSION,
                diagnostics: error.diagnostics.clone(),
                ok: false,
            }) {
                Ok(json) => format!("{json}\n"),
                Err(error) => {
                    return Rendered {
                        stdout: String::new(),
                        stderr: error.to_string(),
                        exit: EXIT_INTERNAL,
                    };
                }
            },
        };
        return Rendered { stdout, stderr: String::new(), exit: EXIT_WORKSPACE };
    }
    let result = crate::error_result(error);
    let resolver = fai_span::SourceMap::new();
    let stdout = match opts.format {
        OutputFormat::Human => result.render_human(&resolver, opts.color),
        OutputFormat::Json => match serde_json::to_string_pretty(&result.to_output(&resolver)) {
            Ok(json) => format!("{json}\n"),
            Err(error) => {
                return Rendered {
                    stdout: String::new(),
                    stderr: format!("internal error: failed to serialize output: {error}\n"),
                    exit: EXIT_INTERNAL,
                };
            }
        },
    };
    Rendered { stdout, stderr: String::new(), exit: EXIT_WORKSPACE }
}

impl Session {
    /// Check a workspace selection, optionally evaluating its closed examples.
    pub fn check(&self, files: &[fai_db::SourceFile], examples: bool) -> CommandResult {
        #[cfg(feature = "rust-reference")]
        if !crate::candidate::active() {
            let mut result = crate::check(self.db(), files);
            if examples && result.ok {
                let failures = crate::check_examples(self.db(), files);
                if !failures.is_empty() {
                    result.diagnostics.extend(failures);
                    crate::sort_diagnostics(&mut result.diagnostics);
                    result.ok = false;
                }
            }
            return result;
        }
        crate::candidate::check(self, files, examples)
    }

    /// Format selected files without writing them.
    pub fn format(&self, files: &[fai_db::SourceFile]) -> FmtResult {
        #[cfg(feature = "rust-reference")]
        if !crate::candidate::active() {
            return crate::fmt(self.db(), files);
        }
        crate::candidate::format(self, files)
    }

    pub(crate) fn library(&self, files: &[fai_db::SourceFile]) -> CommandResult {
        #[cfg(feature = "rust-reference")]
        if !crate::candidate::active() {
            return crate::build_library(self.db(), files);
        }
        crate::candidate::library(self, files)
    }

    fn build(
        &self,
        entry: fai_db::SourceFile,
        out: &camino::Utf8Path,
        native: &NativeDeps,
    ) -> BuildOutcome {
        #[cfg(feature = "rust-reference")]
        if !crate::candidate::active() {
            return crate::build_native_with_deps(self.db(), entry, out, native);
        }
        crate::candidate::build(self, entry, out, native)
    }
}

fn run_check(
    session: &Session,
    path: Option<&camino::Utf8Path>,
    examples: bool,
    opts: RenderOpts,
) -> Rendered {
    let files = match session.select_files_checked(path) {
        Ok(files) => files,
        Err(error) => return render_workspace_error(&error, opts),
    };
    let result = session.check(&files, examples);
    let resolver = session.resolver();
    let mut r = Rendered::default();
    match opts.format {
        OutputFormat::Json => match serde_json::to_string_pretty(&result.to_output(&resolver)) {
            Ok(json) => {
                let _ = writeln!(r.stdout, "{json}");
            }
            Err(error) => {
                let _ = writeln!(r.stderr, "internal error: failed to serialize output: {error}");
                r.exit = EXIT_INTERNAL;
                return r;
            }
        },
        OutputFormat::Human => {
            let _ = write!(r.stdout, "{}", result.render_human(&resolver, opts.color));
        }
    }
    r.exit = if result.ok { EXIT_OK } else { EXIT_FAILURES };
    r
}

fn run_fmt(
    session: &Session,
    path: Option<&camino::Utf8Path>,
    check_only: bool,
    opts: RenderOpts,
) -> Rendered {
    let files = match session.select_files_checked(path) {
        Ok(files) => files,
        Err(error) => return render_workspace_error(&error, opts),
    };
    let result = session.format(&files);
    let mut r = Rendered::default();

    if !check_only {
        for file in &result.files {
            if file.changed {
                let target = session.root().join(&file.path);
                if let Err(error) = std::fs::write(&target, &file.formatted) {
                    let _ = writeln!(r.stderr, "error: failed to write {target}: {error}");
                    r.exit = EXIT_WORKSPACE;
                    return r;
                }
            }
        }
    }

    let resolver = session.resolver();
    match opts.format {
        OutputFormat::Json => match serde_json::to_string_pretty(&result.to_output(&resolver)) {
            Ok(json) => {
                let _ = writeln!(r.stdout, "{json}");
            }
            Err(error) => {
                let _ = writeln!(r.stderr, "internal error: failed to serialize output: {error}");
                r.exit = EXIT_INTERNAL;
                return r;
            }
        },
        OutputFormat::Human => {
            let _ = write!(r.stdout, "{}", result.render_human(&resolver, opts.color, check_only));
        }
    }
    r.exit = if result.has_errors() || (check_only && result.has_changes()) {
        EXIT_FAILURES
    } else {
        EXIT_OK
    };
    r
}

fn run_build(
    session: &Session,
    path: &camino::Utf8Path,
    out: &camino::Utf8Path,
    release: bool,
    opts: RenderOpts,
) -> Rendered {
    let _ = release; // accepted; no effect yet
    if path.as_str().is_empty() && session.is_package_project() {
        return build_project(session, out, release, opts);
    }
    let mut r = Rendered::default();
    let entry = match session.entry_file(path) {
        Ok(entry) => entry,
        Err(error) => return render_workspace_error(&error, opts),
    };
    #[cfg(feature = "rust-reference")]
    if session.is_package_project() && !crate::candidate::active() {
        let checked = crate::check(session.db(), &[entry]);
        if !checked.ok {
            let stdout = match opts.format {
                OutputFormat::Human => checked.render_human(&session.resolver(), opts.color),
                OutputFormat::Json => {
                    match serde_json::to_string_pretty(&checked.to_output(&session.resolver())) {
                        Ok(json) => json + "\n",
                        Err(error) => {
                            return Rendered {
                                stdout: String::new(),
                                stderr: error.to_string(),
                                exit: EXIT_INTERNAL,
                            };
                        }
                    }
                }
            };
            return Rendered { stdout, stderr: String::new(), exit: EXIT_FAILURES };
        }
    }
    let default_out;
    let out = if out.as_str().is_empty() {
        default_out = if session.is_package_project() {
            project_artifact(session, entry, release)
        } else {
            session.root().join(format!(
                "{}{}",
                path.file_stem().unwrap_or("a.out"),
                std::env::consts::EXE_SUFFIX
            ))
        };
        default_out.as_path()
    } else {
        out
    };
    let artifact = if out.is_absolute() { out.to_owned() } else { session.root().join(out) };
    if let Some(parent) = artifact.parent()
        && let Err(source) = std::fs::create_dir_all(parent)
    {
        return render_workspace_error(
            &crate::DriverError::Io { path: parent.to_owned(), source },
            opts,
        );
    }

    // Native dependencies for user `foreign` functions are declared in `fai.toml`
    // at the workspace root (absent for the common, pure case).
    let native = match session.native_dependencies(entry) {
        Ok(deps) => deps,
        Err(error) => return render_workspace_error(&error, opts),
    };
    let outcome = session.build(entry, &artifact, &native);
    let resolver = session.resolver();
    match opts.format {
        OutputFormat::Json => match serde_json::to_string_pretty(&outcome.to_output(&resolver)) {
            Ok(json) => {
                let _ = writeln!(r.stdout, "{json}");
            }
            Err(error) => {
                let _ = writeln!(r.stderr, "internal error: failed to serialize output: {error}");
                r.exit = EXIT_INTERNAL;
                return r;
            }
        },
        OutputFormat::Human => {
            let _ = write!(r.stdout, "{}", outcome.render_human(&resolver, opts.color));
        }
    }
    r.exit = if outcome.ok { EXIT_OK } else { EXIT_FAILURES };
    r
}

fn project_artifact(
    session: &Session,
    file: fai_db::SourceFile,
    release: bool,
) -> camino::Utf8PathBuf {
    let owner = match file.origin(session.db()) {
        fai_db::SourceOrigin::Package(id) => fai_db::package_environment(session.db(), id)
            .map(|package| package.key(session.db()).clone())
            .unwrap_or_default(),
        _ => String::new(),
    };
    let namespace = blake3::hash(owner.as_bytes()).to_hex()[..16].to_owned();
    session
        .root()
        .join(".fai/build")
        .join(crate::build_info().target)
        .join(if release { "release" } else { "debug" })
        .join(namespace)
        .join(format!(
            "{}{}",
            session.executable_name(file).unwrap_or("program"),
            std::env::consts::EXE_SUFFIX
        ))
}

fn build_project(
    session: &Session,
    out: &camino::Utf8Path,
    release: bool,
    opts: RenderOpts,
) -> Rendered {
    let entries = session.executable_files();
    if !out.as_str().is_empty() && entries.len() != 1 {
        return render_workspace_error(
            &crate::DriverError::InvalidSelection(
                "--out requires exactly one selected executable".into(),
            ),
            opts,
        );
    }
    let files: Vec<_> = session
        .user_files()
        .into_iter()
        .filter(|file| !matches!(file.role(session.db()), fai_db::SourceRole::Test))
        .collect();
    let mut result = session.library(&files);
    let mut artifacts = Vec::new();
    if result.ok {
        for entry in entries {
            let target = if out.as_str().is_empty() {
                project_artifact(session, entry, release)
            } else if out.is_absolute() {
                out.to_owned()
            } else {
                session.root().join(out)
            };
            if let Some(parent) = target.parent()
                && let Err(source) = std::fs::create_dir_all(parent)
            {
                return render_workspace_error(
                    &crate::DriverError::Io { path: parent.to_owned(), source },
                    opts,
                );
            }
            let native = match session.native_dependencies(entry) {
                Ok(native) => native,
                Err(error) => return render_workspace_error(&error, opts),
            };
            let built = session.build(entry, &target, &native);
            result.ok &= built.ok;
            result.diagnostics.extend(built.diagnostics);
            artifacts.extend(built.artifact);
        }
    }
    let stdout = match opts.format {
        OutputFormat::Json => {
            let wire = result.to_output(&session.resolver());
            let output = serde_json::json!({"schemaVersion": wire.schema_version, "ok": result.ok, "diagnostics": wire.diagnostics,
                "artifact": if artifacts.len() == 1 { artifacts.first() } else { None }, "artifacts": artifacts});
            format!("{output}\n")
        }
        OutputFormat::Human => {
            let mut text = result.render_human(&session.resolver(), opts.color);
            for artifact in artifacts {
                let _ = writeln!(text, "built {artifact}");
            }
            text
        }
    };
    Rendered {
        stdout,
        stderr: String::new(),
        exit: if result.ok { EXIT_OK } else { EXIT_FAILURES },
    }
}

fn run_query_command(session: &Session, request: &QueryRequest, opts: RenderOpts) -> Rendered {
    let result = run_query(session, request);
    let mut r = Rendered::default();
    match opts.format {
        OutputFormat::Json => {
            let _ = writeln!(r.stdout, "{}", result.json);
        }
        OutputFormat::Human => {
            let _ = writeln!(r.stdout, "{}", result.human);
        }
    }
    r.exit = if result.ok { EXIT_OK } else { EXIT_FAILURES };
    r
}
