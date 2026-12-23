//! The `fai` command-line client.
//!
//! [`run`] is the in-process entry point: it parses arguments, dispatches to the
//! driver (directly, or through the per-workspace daemon), and writes output to
//! the provided streams, returning a process exit code. `main` is a thin wrapper
//! around it; tests call it directly with captured buffers.
//!
//! Build/dev/query commands route through the warm daemon by default; `--no-daemon`
//! (and the hidden worker/daemon subcommands) run in-process. The daemon and the
//! in-process path share `fai_driver::run_command`, so their output is identical.

mod cli;
mod junit;

use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;

use camino::{Utf8Path, Utf8PathBuf};
use clap::Parser;
use clap::error::ErrorKind;
use fai_driver::{
    CommandSpec, DriverError, OutputFormat, QueryRequest, RenderOpts, Rendered, Session,
};

use crate::cli::{
    BuildArgs, Cli, ColorChoice, Command, DaemonCommand, GlobalArgs, MessageFormat, QueryCommand,
    RunArgs,
};

/// Success: no errors.
const EXIT_OK: i32 = 0;
/// The operation completed but reported failures.
#[cfg(any(test, feature = "rust-reference"))]
const EXIT_FAILURES: i32 = 1;
/// Usage error (bad arguments/flags).
const EXIT_USAGE: i32 = 2;
/// Workspace/IO error.
const EXIT_WORKSPACE: i32 = 3;
/// Internal error (should not happen).
const EXIT_INTERNAL: i32 = 4;
/// A run worker terminated abnormally (e.g. by a signal).
const EXIT_CRASH: i32 = 134;

/// Parses `args`, runs the requested command, and returns a process exit code.
///
/// Output is written to `out`/`err` rather than the process streams so the whole
/// CLI is testable in-process. `--help`/`--version` are rendered to `out` with
/// exit `0`; other argument errors go to `err` with exit `2`.
pub fn run<I, T>(args: I, out: &mut dyn Write, err: &mut dyn Write) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    match Cli::try_parse_from(args) {
        Ok(parsed) => dispatch(parsed, out, err),
        Err(error) => match error.kind() {
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                let _ = write!(out, "{error}");
                EXIT_OK
            }
            _ => {
                let _ = write!(err, "{error}");
                EXIT_USAGE
            }
        },
    }
}

/// Binary entry with exact installed-toolchain dispatch before opening a daemon.
/// Embedders may use [`run`] to keep execution in the current process.
pub fn run_process<I, T>(args: I, out: &mut dyn Write, err: &mut dyn Write) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let _lease = if args.len() == 2 && args[1] == "build-info" {
        None
    } else {
        match fai_toolchain::lease_current() {
            Ok(lease) => lease,
            Err(error) => {
                let _ = writeln!(err, "fai: {error}");
                return EXIT_WORKSPACE;
            }
        }
    };
    if let Ok(parsed) = Cli::try_parse_from(args.clone()) {
        let skip = matches!(
            parsed.command,
            Command::BuildInfo
                | Command::Init(_)
                | Command::Toolchain { .. }
                | Command::DaemonServe
                | Command::Daemon { .. }
        );
        #[cfg(feature = "rust-reference")]
        let skip = skip
            || matches!(
                parsed.command,
                Command::RunWorker(_) | Command::TestWorker(_) | Command::SuiteWorker { .. }
            );
        if !skip {
            let format =
                parsed.global.message_format.unwrap_or_else(|| default_format(&parsed.command));
            let selected = (|| -> Result<Option<fai_driver::InstalledCompiler>, DriverError> {
                let root = command_root(&parsed)?;
                let Some(required) = fai_driver::required_project_compiler(&root)? else {
                    return Ok(None);
                };
                if required.to_string() == env!("CARGO_PKG_VERSION") {
                    return Ok(None);
                }
                if std::env::var_os("FAI_TOOLCHAIN_DISPATCHED").is_some() {
                    return Err(fai_package::ProviderFailure {
                        code: fai_package::COMPILER_MISMATCH,
                        message:
                            "selected executable did not activate the required compiler release"
                                .into(),
                    }
                    .into());
                }
                fai_driver::select_compiler(&required).map(Some)
            })();
            match selected {
                Ok(Some(compiler)) => {
                    #[cfg(windows)]
                    fai_toolchain::prevent_stdio_inheritance();
                    return match std::process::Command::new(&compiler.executable)
                        .args(args.iter().skip(1))
                        .env("FAI_TOOLCHAIN_DISPATCHED", compiler.version.to_string())
                        .status()
                    {
                        Ok(status) => status.code().unwrap_or(EXIT_CRASH),
                        Err(error) => {
                            emit_error(&metadata_error(error.to_string()), format, false, out, err)
                        }
                    };
                }
                Ok(None) => {}
                Err(error) => return emit_error(&error, format, false, out, err),
            }
        }
    }
    run(args, out, err)
}

/// Runs a successfully parsed command.
fn dispatch(mut parsed: Cli, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    init_tracing(parsed.global.verbose, parsed.global.quiet);

    let format = parsed.global.message_format.unwrap_or_else(|| default_format(&parsed.command));
    let color = use_color(parsed.global.color);
    let log = parsed.global.protocol_log.clone().map(Utf8PathBuf::into_std_path_buf);

    // Subcommands that always run in this process, never through the daemon.
    match &parsed.command {
        Command::Toolchain { sub } => {
            let result = match sub {
                cli::ToolchainCommand::List => fai_driver::installed_compilers(),
                cli::ToolchainCommand::Register { executable } => {
                    fai_driver::register_compiler(executable).map(|compiler| vec![compiler])
                }
            };
            return match result {
                Ok(compilers) => {
                    if matches!(format, MessageFormat::Json) {
                        let _ = writeln!(
                            out,
                            "{}",
                            serde_json::json!({"schemaVersion": 1, "toolchains": compilers})
                        );
                    } else {
                        for compiler in compilers {
                            let _ = writeln!(
                                out,
                                "{} {} {}",
                                compiler.version, compiler.target, compiler.executable
                            );
                        }
                    }
                    EXIT_OK
                }
                Err(error) => emit_error(&error, format, color, out, err),
            };
        }
        Command::Init(args) => {
            let root = match workspace_root(Some(
                parsed.global.project.clone().unwrap_or_else(|| Utf8PathBuf::from(".")),
            )) {
                Ok(root) => root,
                Err(error) => return emit_error(&error, format, color, out, err),
            };
            let path = root.join(&args.path);
            if let Err(error) = fai_driver::init_package(&path, args.name.as_deref(), args.library)
            {
                return emit_error(&error, format, color, out, err);
            }
            if matches!(format, MessageFormat::Json) {
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::json!({"schemaVersion": 1, "command": "init", "ok": true, "path": path})
                );
            } else {
                let _ = writeln!(out, "created package at {path}");
            }
            return EXIT_OK;
        }
        Command::BuildInfo => {
            return match serde_json::to_writer(&mut *out, &fai_driver::build_info()) {
                Ok(()) => {
                    if writeln!(out).is_ok() {
                        EXIT_OK
                    } else {
                        EXIT_INTERNAL
                    }
                }
                Err(error) => {
                    let _ = writeln!(err, "cannot write build metadata: {error}");
                    EXIT_INTERNAL
                }
            };
        }
        #[cfg(feature = "rust-reference")]
        Command::RunWorker(args) => return run_worker(&args.bundle, &args.args, err),
        #[cfg(feature = "rust-reference")]
        Command::TestWorker(args) => return run_test_worker(&args.bundle, args.start, err),
        #[cfg(feature = "rust-reference")]
        Command::SuiteWorker { request, output } => {
            return fai_driver::named_suite_worker(request.as_std_path(), output.as_std_path());
        }
        Command::DaemonServe => return run_daemon_serve(&parsed.global, err),
        _ => {}
    }

    let mut root = match command_root(&parsed) {
        Ok(root) => root,
        Err(error) => return emit_error(&error, format, color, out, err),
    };
    if parsed.global.project.is_none() {
        let cwd = match current_directory() {
            Ok(cwd) => cwd,
            Err(error) => return emit_error(&error, format, color, out, err),
        };
        absolute_selections(&mut parsed.command, &cwd);
    }
    if parsed.global.project.is_none()
        && !root.join("fai.toml").is_file()
        && matches!(
            parsed.command,
            Command::Check(_) | Command::Test(_) | Command::Build(_) | Command::Run(_)
        )
        && selected_file(&parsed.command).is_none_or(|path| !path.is_file())
    {
        return emit_error(
            &metadata_error(
                "outside a project, select one .fai file or create a package with fai init".into(),
            ),
            format,
            color,
            out,
            err,
        );
    }
    if let Some(package) = &parsed.global.package {
        root = match fai_driver::project_package_root_with_options(
            &root,
            package,
            &parsed.global.options(),
        ) {
            Ok(root) => root,
            Err(error) => return emit_error(&error, format, color, out, err),
        };
    }

    if let Command::Publish(args) = &parsed.command {
        let targets = match parsed
            .global
            .targets
            .iter()
            .map(|target| fai_package::TargetPlatform::parse(target))
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(targets) => targets,
            Err(error) => {
                return emit_error(&metadata_error(error.to_string()), format, color, out, err);
            }
        };
        let options = fai_driver::PublishOptions {
            intents: args.intents.clone(),
            plan: args.plan,
            resume: args.resume,
            remote: args.remote.clone(),
            branch: args.branch.clone(),
            targets,
        };
        return match fai_driver::publish(&root, &options, &parsed.global.options()) {
            Ok(result) => {
                if matches!(format, MessageFormat::Json) {
                    match serde_json::to_string_pretty(&result) {
                        Ok(json) => {
                            let _ = writeln!(out, "{json}");
                        }
                        Err(error) => {
                            let _ = writeln!(err, "{error}");
                            return EXIT_INTERNAL;
                        }
                    }
                } else {
                    let _ = writeln!(out, "{} release {}", result.status, result.commit);
                    for package in &result.packages {
                        let _ = writeln!(
                            out,
                            "{}: {} -> {} ({})",
                            package.name, package.before, package.version, package.tag
                        );
                    }
                    for change in &result.api_changes {
                        let _ = writeln!(out, "API {}: {}", change.kind, change.name);
                    }
                    if !result.api_complete {
                        let _ = writeln!(
                            out,
                            "API comparison is partial; public re-export expansion or baseline data is incomplete"
                        );
                    }
                }
                for notice in &result.notices {
                    let _ = writeln!(err, "{notice}");
                }
                EXIT_OK
            }
            Err(error) => emit_error(&error, format, color, out, err),
        };
    }
    if let Some(command) = package_command(&parsed.command) {
        let command = match command {
            Ok(command) => command,
            Err(error) => return emit_error(&error, format, color, out, err),
        };
        let targets = match parsed
            .global
            .targets
            .iter()
            .map(|target| fai_package::TargetPlatform::parse(target))
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(targets) => targets,
            Err(error) => {
                return emit_error(&metadata_error(error.to_string()), format, color, out, err);
            }
        };
        return match fai_driver::run_package_command(
            &root,
            &command,
            &parsed.global.options(),
            &targets,
        ) {
            Ok(output) => {
                if matches!(format, MessageFormat::Json) {
                    match serde_json::to_string_pretty(&output) {
                        Ok(json) => {
                            let _ = writeln!(out, "{json}");
                        }
                        Err(error) => {
                            let _ = writeln!(err, "{error}");
                            return EXIT_INTERNAL;
                        }
                    }
                } else {
                    let _ = writeln!(
                        out,
                        "{}: {} graph target(s), {:?} context",
                        output.command,
                        output.targets.len(),
                        output.context
                    );
                    for change in &output.changes {
                        let _ = writeln!(
                            out,
                            "{} {:?}: {:?} -> {:?}",
                            change.kind,
                            change.package,
                            change.before.as_ref().map(|selection| &selection.version),
                            change.after.as_ref().map(|selection| &selection.version)
                        );
                    }
                    if let Some(graph) = &output.graph {
                        for package in &graph.packages {
                            let _ = writeln!(
                                out,
                                "{:?} {} ({:?})",
                                package.logical, package.version, package.source
                            );
                        }
                    }
                    if let Some(why) = &output.why {
                        let _ = writeln!(out, "{why}");
                    }
                }
                for notice in &output.notices {
                    let _ = writeln!(err, "{notice}");
                }
                for graph in &output.stale_graphs {
                    let _ = writeln!(err, "stale graph: {graph}");
                }
                if output.context == fai_package::LockContext::Local {
                    let _ = err.write_all(fai_driver::LOCAL_CONTEXT_NOTICE.as_bytes());
                }
                EXIT_OK
            }
            Err(error) => emit_error(&error, format, color, out, err),
        };
    }
    if parsed.global.targets.iter().any(|target| target != fai_driver::build_info().target) {
        return emit_error(&metadata_error("compilation supports only the host target; use resolve/update for other metadata targets".into()), format, color, out, err);
    }

    match &parsed.command {
        Command::Check(args) => {
            let spec = CommandSpec::Check { path: args.path.clone(), examples: !args.no_examples };
            route(&parsed.global, &root, spec, format, color, log, out, err)
        }
        Command::Fmt(args) => {
            let spec = CommandSpec::Fmt { path: args.path.clone(), check: args.check };
            route(&parsed.global, &root, spec, format, color, log, out, err)
        }
        Command::Build(args) => {
            let spec = match build_spec(args, &root, &parsed.global.options()) {
                Ok(spec) => spec,
                Err(error) => return emit_error(&error, format, color, out, err),
            };
            route(&parsed.global, &root, spec, format, color, log, out, err)
        }
        Command::Query { sub } => {
            let spec = CommandSpec::Query(to_request(sub));
            route(&parsed.global, &root, spec, format, color, log, out, err)
        }
        Command::Run(args) => run_program(&parsed.global, &root, args, log, out, err),
        Command::Test(args) => run_test(&parsed.global, &root, args, format, color, log, out, err),
        // The language server owns the stdio loop directly (it speaks LSP, not the
        // CLI's command envelopes), so it bypasses the usual command routing.
        Command::Lsp => fai_lsp::run_stdio_with_options(root, parsed.global.options()),
        Command::Daemon { sub } => run_daemon_command(&root, sub, log, out, err),
        Command::BuildInfo
        | Command::Toolchain { .. }
        | Command::Publish(_)
        | Command::Init(_)
        | Command::Add(_)
        | Command::Remove(_)
        | Command::Resolve
        | Command::Fetch
        | Command::Vendor { .. }
        | Command::Update { .. }
        | Command::Deps { .. }
        | Command::DaemonServe => {
            unreachable!("handled above")
        }
        #[cfg(feature = "rust-reference")]
        Command::RunWorker(_) | Command::TestWorker(_) | Command::SuiteWorker { .. } => {
            unreachable!("handled above")
        }
    }
}

fn package_command(command: &Command) -> Option<Result<fai_driver::PackageCommand, DriverError>> {
    use fai_driver::PackageCommand as Package;
    let result = match command {
        Command::Resolve => Ok(Package::Resolve),
        Command::Fetch => Ok(Package::Fetch),
        Command::Vendor { directory } => directory
            .as_deref()
            .map(fai_package::PackagePath::parse)
            .transpose()
            .map(|directory| Package::Vendor { directory })
            .map_err(|error| metadata_error(error.to_string())),
        Command::Update { packages } => Ok(Package::Update(packages.clone())),
        Command::Deps { sub } => Ok(Package::Deps {
            why: sub.as_ref().map(|cli::DepsCommand::Why { selector }| selector.clone()),
        }),
        Command::Remove(args) => fai_package::DependencyAlias::parse(&args.alias)
            .map(|alias| Package::Remove { alias, development: args.dev })
            .map_err(|error| metadata_error(error.to_string())),
        Command::Add(args) => (|| {
            let version = args
                .version
                .as_deref()
                .map(fai_package::VersionRequirement::parse)
                .transpose()
                .map_err(|error| metadata_error(error.to_string()))?;
            let default_version = args.version.is_none()
                && args.rev.is_none()
                && args.branch.is_none()
                && args.path.is_none();
            let dependency = if let Some(path) = &args.path {
                fai_package::Dependency::Path { path: path.to_string(), version }
            } else {
                let repository =
                    fai_package::GitRepository::parse(args.source.as_deref().unwrap_or_default())
                        .map_err(|error| metadata_error(error.to_string()))?;
                let subdir = args
                    .subdir
                    .as_deref()
                    .map(fai_package::PackagePath::parse)
                    .transpose()
                    .map_err(|error| metadata_error(error.to_string()))?
                    .unwrap_or_else(fai_package::PackagePath::root);
                let selector = if let Some(branch) = &args.branch {
                    fai_package::GitSelector::Branch(
                        fai_package::GitBranch::parse(branch)
                            .map_err(|error| metadata_error(error.to_string()))?,
                    )
                } else if let Some(revision) = &args.rev {
                    fai_package::GitSelector::Revision(
                        fai_package::GitRevision::parse(revision)
                            .map_err(|error| metadata_error(error.to_string()))?,
                    )
                } else {
                    fai_package::GitSelector::Version(version.unwrap_or_default())
                };
                fai_package::Dependency::Git {
                    package: fai_package::GitPackage { repository, subdir },
                    selector,
                }
            };
            let alias = args
                .alias
                .as_deref()
                .map(fai_package::DependencyAlias::parse)
                .transpose()
                .map_err(|error| metadata_error(error.to_string()))?;
            Ok(Package::Add { dependency, alias, development: args.dev, default_version })
        })(),
        _ => return None,
    };
    Some(result)
}

fn metadata_error(message: String) -> DriverError {
    fai_package::ProviderFailure { code: fai_package::INVALID_MANIFEST, message }.into()
}

/// Runs a daemon-eligible command: through the warm daemon by default, in-process
/// under `--no-daemon` or as a fallback when the daemon is unreachable.
#[allow(clippy::too_many_arguments)]
fn route(
    global: &GlobalArgs,
    root: &Utf8Path,
    spec: CommandSpec,
    format: MessageFormat,
    color: bool,
    log: Option<PathBuf>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let opts = RenderOpts { format: to_output_format(format), color };
    let path = match &spec {
        CommandSpec::Check { path, .. } | CommandSpec::Fmt { path, .. } => path.as_deref(),
        CommandSpec::Build { path, .. } => Some(path.as_path()),
        _ => None,
    };
    let rendered = if let Some(file) = standalone(global, root, path) {
        match Session::open_standalone(file) {
            Ok(session) => fai_driver::run_command(&session, &spec, opts),
            Err(error) => return emit_error(&error, format, color, out, err),
        }
    } else if global.no_daemon {
        match run_in_process(root, &spec, opts, global.options()) {
            Ok(rendered) => rendered,
            Err(error) => return emit_error(&error, format, color, out, err),
        }
    } else {
        match fai_server::run_command_in_context(
            root,
            spec.clone(),
            opts,
            Vec::new(),
            log,
            global.options(),
        ) {
            Ok(rendered) => rendered,
            Err(error) if error.may_have_executed() => {
                return emit_error(
                    &DriverError::CommandOutcomeUnknown(error.to_string()),
                    format,
                    color,
                    out,
                    err,
                );
            }
            Err(daemon_error) => {
                let _ = writeln!(
                    err,
                    "warning [{}]: daemon unavailable ({daemon_error}); running in-process",
                    fai_driver::DAEMON_UNAVAILABLE
                );
                match run_in_process(root, &spec, opts, global.options()) {
                    Ok(rendered) => rendered,
                    Err(error) => return emit_error(&error, format, color, out, err),
                }
            }
        }
    };

    let _ = out.write_all(rendered.stdout.as_bytes());
    let _ = err.write_all(rendered.stderr.as_bytes());
    rendered.exit
}

/// Runs `spec` against a freshly opened session in this process.
fn run_in_process(
    root: &Utf8Path,
    spec: &CommandSpec,
    opts: RenderOpts,
    project: fai_driver::ProjectOptions,
) -> Result<Rendered, DriverError> {
    let session = Session::open_with_options(root.to_owned(), project)?;
    Ok(fai_driver::run_command(&session, spec, opts))
}

/// Runs `fai test`: through the daemon (which supervises isolated worker processes
/// and streams per-contract `$/testEvent`s) by default, or in-process under
/// `--no-daemon` / as a fallback when the daemon is unreachable.
#[allow(clippy::too_many_arguments)]
fn run_test(
    global: &GlobalArgs,
    root: &Utf8Path,
    args: &cli::TestArgs,
    format: MessageFormat,
    color: bool,
    log: Option<PathBuf>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut report = None;
    let exit = run_test_inner(global, root, args, format, color, log, out, err, &mut report);
    let Some(path) = &args.junit else { return exit };
    let missing = report.is_none();
    let xml = report.unwrap_or_else(|| {
        fai_driver::junit_error_report(
            "test execution ended before a report was available; see compiler diagnostics",
        )
    });
    let path = root.join(path);
    if let Err(error) = junit::write_report(path.as_std_path(), &xml) {
        let _ = writeln!(
            err,
            "error [{}]: failed to write JUnit report {path}: {error}",
            fai_driver::WORKSPACE_ERROR
        );
        return EXIT_WORKSPACE;
    }
    if missing && exit == EXIT_OK { EXIT_INTERNAL } else { exit }
}

#[allow(clippy::too_many_arguments)]
fn run_test_inner(
    global: &GlobalArgs,
    root: &Utf8Path,
    args: &cli::TestArgs,
    format: MessageFormat,
    color: bool,
    log: Option<PathBuf>,
    out: &mut dyn Write,
    err: &mut dyn Write,
    junit: &mut Option<String>,
) -> i32 {
    let defaults = fai_driver::TestConfig::default();
    let config = fai_driver::TestConfig {
        seed: args.seed.unwrap_or(defaults.seed),
        trials: args.count.unwrap_or(defaults.trials),
        max_size: args.max_size.unwrap_or(defaults.max_size),
    };
    let single = standalone(global, root, args.path.as_deref());
    if global.no_daemon || single.is_some() {
        return run_test_in_process(
            root,
            args,
            config,
            format,
            color,
            out,
            err,
            global.options(),
            single,
            junit,
        );
    }
    let opts = RenderOpts { format: to_output_format(format), color };
    match fai_server::test_in_context(
        root,
        args.path.as_deref(),
        args.r#match.as_deref(),
        args.seed,
        args.count,
        args.max_size,
        opts,
        log,
        out,
        err,
        global.options(),
        args.junit.as_ref().map(|_| &mut *junit),
        fai_driver::TestOptions { list: args.list, deny_focused: args.deny_focused },
    ) {
        Ok(exit) => exit,
        Err(daemon_error) => {
            let _ = writeln!(
                err,
                "warning [{}]: daemon unavailable ({daemon_error}); running in-process",
                fai_driver::DAEMON_UNAVAILABLE
            );
            run_test_in_process(
                root,
                args,
                config,
                format,
                color,
                out,
                err,
                global.options(),
                None,
                junit,
            )
        }
    }
}

/// Runs `fai test` in this process: builds the plan warm, then supervises the
/// isolated worker(s) locally, printing live per-contract lines (human mode) and
/// then the final report. The `--no-daemon` / fallback path.
#[allow(clippy::too_many_arguments)]
fn run_test_in_process(
    root: &Utf8Path,
    args: &cli::TestArgs,
    config: fai_driver::TestConfig,
    format: MessageFormat,
    color: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
    project: fai_driver::ProjectOptions,
    single: Option<&Utf8Path>,
    junit: &mut Option<String>,
) -> i32 {
    let session = match single.map_or_else(
        || Session::open_with_options(root.to_owned(), project),
        Session::open_standalone,
    ) {
        Ok(session) => session,
        Err(error) => {
            if args.junit.is_some() {
                *junit = Some(crate::junit::preparation_error(
                    &error,
                    RenderOpts { format: to_output_format(format), color },
                ));
            }
            return emit_error(&error, format, color, out, err);
        }
    };
    if session.has_local_overrides() {
        let _ = err.write_all(fai_driver::LOCAL_CONTEXT_NOTICE.as_bytes());
    }
    for notice in session.package_notices() {
        let _ = writeln!(err, "{notice}");
    }
    let files = match session.select_files_checked(args.path.as_deref()) {
        Ok(files) => files,
        Err(error) => {
            if args.junit.is_some() {
                *junit = Some(crate::junit::preparation_error(
                    &error,
                    RenderOpts { format: to_output_format(format), color },
                ));
            }
            return emit_error(&error, format, color, out, err);
        }
    };
    let options = fai_driver::TestOptions { list: args.list, deny_focused: args.deny_focused };
    #[cfg(feature = "rust-reference")]
    if !fai_driver::candidate::active() {
        return reference_tests(
            &session, &files, args, config, options, format, color, junit, out, err,
        );
    }
    let prepared = fai_driver::prepare_candidate_tests(
        &session,
        &files,
        args.r#match.as_deref(),
        config,
        options,
    );
    drop(session);
    let mut notify = |update: fai_driver::CandidateProgress<'_>| {
        if matches!(format, MessageFormat::Human) {
            let text = match update {
                fai_driver::CandidateProgress::Header(text) => text,
                fai_driver::CandidateProgress::Event(event) => {
                    fai_driver::render_test_event_line(event, color)
                }
            };
            let _ = out.write_all(text.as_bytes());
            let _ = out.flush();
        }
    };
    let run = match prepared
        .map_err(|e| e.to_string())
        .and_then(|tests| tests.execute_streamed(&mut notify))
    {
        Ok(run) => run,
        Err(problem) => {
            if args.junit.is_some() {
                *junit = Some(fai_driver::junit_error_report(&problem));
            }
            let _ = writeln!(err, "error: {problem}");
            return EXIT_WORKSPACE;
        }
    };
    if args.junit.is_some() {
        *junit = Some(run.junit());
    }
    let rendered = run.render(RenderOpts { format: to_output_format(format), color });
    let _ = out.write_all(rendered.stdout.as_bytes());
    let _ = err.write_all(rendered.stderr.as_bytes());
    rendered.exit
}

#[cfg(feature = "rust-reference")]
#[allow(clippy::too_many_arguments)]
fn reference_tests(
    session: &Session,
    files: &[fai_driver::SourceFile],
    args: &cli::TestArgs,
    config: fai_driver::TestConfig,
    options: fai_driver::TestOptions,
    format: MessageFormat,
    color: bool,
    junit: &mut Option<String>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut plan = fai_driver::build_test_plan_with_options(
        session.db(),
        files,
        args.r#match.as_deref(),
        config,
        options,
    );
    fai_driver::configure_test_plan(&mut plan, session);
    if matches!(format, MessageFormat::Human) {
        let _ = out.write_all(plan.render_header().as_bytes());
        let _ = out.flush();
    }
    let mut on_event = |event: &fai_driver::ContractEvent| {
        if matches!(format, MessageFormat::Human) {
            let _ = out.write_all(fai_driver::render_test_event_line(event, color).as_bytes());
            let _ = out.flush();
        }
    };
    let execution = fai_driver::execute_tests(&plan, &mut on_event);
    let outcome = fai_driver::assemble_execution(&plan, &execution);
    if args.junit.is_some() {
        *junit = Some(fai_driver::render_junit(&plan, &outcome));
    }
    let resolver = &plan.render_spans;
    match format {
        MessageFormat::Json => match serde_json::to_string_pretty(&outcome.to_output(resolver)) {
            Ok(json) => {
                let _ = writeln!(out, "{json}");
            }
            Err(error) => {
                let _ = writeln!(err, "internal error: failed to serialize output: {error}");
                return EXIT_INTERNAL;
            }
        },
        MessageFormat::Human => {
            let _ = write!(out, "{}", outcome.render_human(resolver, color));
        }
    }
    if outcome.ok { EXIT_OK } else { EXIT_FAILURES }
}

/// The worker side of `fai test`: reads a serialized test bundle and checks its
/// contracts from `start` in this process, writing one result frame per contract
/// to stdout (the supervisor reads them).
#[cfg(feature = "rust-reference")]
fn run_test_worker(bundle_path: &Utf8Path, start: usize, err: &mut dyn Write) -> i32 {
    let bytes = match std::fs::read(bundle_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = writeln!(err, "error: failed to read test bundle {bundle_path}: {error}");
            return EXIT_WORKSPACE;
        }
    };
    let bundle: fai_driver::TestWireBundle = match fai_driver::test_bundle_from_slice(&bytes) {
        Ok(bundle) => bundle,
        Err(error) => {
            let _ = writeln!(err, "error: malformed test bundle: {error}");
            return EXIT_WORKSPACE;
        }
    };
    let mut stdout = std::io::stdout().lock();
    fai_driver::jit_test_bundle(&bundle, start, &mut stdout)
}

/// Builds the `build` command spec, resolving the output path to absolute.
fn build_spec(
    args: &BuildArgs,
    root: &Utf8Path,
    project: &fai_driver::ProjectOptions,
) -> Result<CommandSpec, DriverError> {
    let path = match &args.bin {
        Some(name) => fai_driver::project_entry_path_with_options(root, Some(name), project)?,
        None => args.path.clone(),
    };
    let requested = args.out.clone().unwrap_or_default();
    let out = if requested.is_absolute() || requested.as_str().is_empty() {
        requested
    } else {
        root.join(requested)
    };
    Ok(CommandSpec::Build { path, out, release: args.release })
}

/// Runs the per-workspace daemon in this process (the `__daemon-serve` worker).
fn run_daemon_serve(global: &GlobalArgs, err: &mut dyn Write) -> i32 {
    let root = match workspace_root(global.project.clone()) {
        Ok(root) => root,
        Err(error) => {
            let _ = writeln!(err, "error: {error}");
            return EXIT_WORKSPACE;
        }
    };
    match fai_server::serve(root) {
        Ok(()) => EXIT_OK,
        Err(error) => {
            let _ = writeln!(err, "daemon error: {error}");
            EXIT_WORKSPACE
        }
    }
}

/// Manages the per-workspace daemon (`fai daemon ...`).
fn run_daemon_command(
    root: &Utf8Path,
    sub: &DaemonCommand,
    log: Option<PathBuf>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    match sub {
        DaemonCommand::Status => match fai_server::status(root, log) {
            Ok(Some(info)) => {
                let _ = writeln!(
                    out,
                    "daemon running: pid {}, version {}, protocol {}, uptime {}s",
                    info.pid, info.compiler_version, info.protocol_version, info.uptime_secs
                );
                let avg_ms = if info.commands_served == 0 {
                    0.0
                } else {
                    info.command_micros_total as f64 / info.commands_served as f64 / 1000.0
                };
                let _ = writeln!(
                    out,
                    "  commands served: {} (avg {:.1}ms, max {:.1}ms)",
                    info.commands_served,
                    avg_ms,
                    info.command_micros_max as f64 / 1000.0
                );
                let _ = writeln!(out, "  peak concurrency: {}", info.max_concurrency);
                let _ = writeln!(out, "  compiler build: {}", info.compiler_build_id);
                EXIT_OK
            }
            Ok(None) => {
                let _ = writeln!(out, "no daemon running for this workspace");
                EXIT_OK
            }
            Err(error) => daemon_error(err, &error),
        },
        DaemonCommand::Start => match fai_server::start(root, log) {
            Ok(()) => {
                let _ = writeln!(out, "daemon running");
                EXIT_OK
            }
            Err(error) => daemon_error(err, &error),
        },
        DaemonCommand::Stop => match fai_server::stop(root, log) {
            Ok(true) => {
                let _ = writeln!(out, "daemon stopped");
                EXIT_OK
            }
            Ok(false) => {
                let _ = writeln!(out, "no daemon running for this workspace");
                EXIT_OK
            }
            Err(error) => daemon_error(err, &error),
        },
        DaemonCommand::Restart => match fai_server::restart(root, log) {
            Ok(()) => {
                let _ = writeln!(out, "daemon restarted");
                EXIT_OK
            }
            Err(error) => daemon_error(err, &error),
        },
        DaemonCommand::Tap => match fai_server::tap(root, log, out, err) {
            Ok(()) => EXIT_OK,
            Err(error) => daemon_error(err, &error),
        },
    }
}

/// Reports a daemon-control error and returns the workspace exit code.
fn daemon_error(err: &mut dyn Write, error: &fai_server::DaemonError) -> i32 {
    let _ = writeln!(err, "error: {error}");
    EXIT_WORKSPACE
}

fn submitted_error(err: &mut dyn Write, error: &fai_server::DaemonError) -> i32 {
    let _ = writeln!(
        err,
        "error [{}]: {}",
        fai_driver::INDETERMINATE_COMMAND,
        DriverError::CommandOutcomeUnknown(error.to_string())
    );
    EXIT_WORKSPACE
}

/// Exit code for a program that failed to compile.
const EXIT_COMPILE_ERROR: i32 = 4;

/// Runs `fai run`: through the daemon (which supervises an isolated worker and
/// streams its output) by default, or in-process under `--no-daemon` / as a
/// fallback when the daemon is unreachable.
fn run_program(
    global: &GlobalArgs,
    root: &Utf8Path,
    args: &RunArgs,
    log: Option<PathBuf>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let path = match &args.bin {
        Some(name) => {
            match fai_driver::project_entry_path_with_options(root, Some(name), &global.options()) {
                Ok(path) => path,
                Err(error) => {
                    let _ = writeln!(err, "error: {error}");
                    return EXIT_WORKSPACE;
                }
            }
        }
        None => args.path.clone(),
    };
    let single = standalone(global, root, Some(&path)).is_some();
    if global.no_daemon || single {
        return run_in_process_worker(root, &path, &args.args, err, global.options(), single);
    }
    match fai_server::run_in_context(
        root,
        path.as_str(),
        &args.args,
        log,
        out,
        err,
        global.options(),
    ) {
        Ok(exit) => exit,
        Err(error) if error.may_have_executed() => submitted_error(err, &error),
        Err(daemon_error) => {
            let _ = writeln!(
                err,
                "warning [{}]: daemon unavailable ({daemon_error}); running in-process",
                fai_driver::DAEMON_UNAVAILABLE
            );
            run_in_process_worker(root, &path, &args.args, err, global.options(), false)
        }
    }
}

/// Builds the run bundle in this process and runs it in an isolated worker with
/// inherited stdio (the `--no-daemon` / fallback path).
fn run_in_process_worker(
    root: &Utf8Path,
    path: &Utf8Path,
    program_args: &[String],
    err: &mut dyn Write,
    project: fai_driver::ProjectOptions,
    single: bool,
) -> i32 {
    let session = match if single {
        Session::open_standalone(path)
    } else {
        Session::open_with_options(root.to_owned(), project)
    } {
        Ok(session) => session,
        Err(error) => {
            let _ = writeln!(err, "error: {error}");
            return EXIT_WORKSPACE;
        }
    };
    if session.has_local_overrides() {
        let _ = err.write_all(fai_driver::LOCAL_CONTEXT_NOTICE.as_bytes());
    }
    for notice in session.package_notices() {
        let _ = writeln!(err, "{notice}");
    }
    let entry = match session.entry_file(path) {
        Ok(entry) => entry,
        Err(error) => {
            let _ = writeln!(err, "error: {error}");
            return EXIT_WORKSPACE;
        }
    };
    #[cfg(feature = "rust-reference")]
    if !fai_driver::candidate::active() {
        return run_reference(&session, entry, program_args, err);
    }
    match fai_driver::candidate::image(&session, entry, program_args) {
        Ok(image) => spawn_worker(&image, program_args, &[], err),
        Err(problem) => {
            let _ = writeln!(err, "{}", problem.trim_end_matches('\n'));
            EXIT_COMPILE_ERROR
        }
    }
}

#[cfg(feature = "rust-reference")]
fn run_reference(
    session: &Session,
    entry: fai_driver::SourceFile,
    program_args: &[String],
    err: &mut dyn Write,
) -> i32 {
    if session.is_package_project() {
        let checked = fai_driver::check(session.db(), &[entry]);
        if !checked.ok {
            let _ = write!(err, "{}", checked.render_human(&session.resolver(), false));
            return EXIT_COMPILE_ERROR;
        }
    }

    // Native dependencies (for user `foreign` functions) come from `fai.toml` at
    // the workspace root; absent for a pure program.
    let native = match session.native_dependencies(entry) {
        Ok(deps) => deps,
        Err(message) => {
            let _ = writeln!(err, "error: {message}");
            return EXIT_WORKSPACE;
        }
    };
    let result = fai_driver::build_run_bundle_with_deps(session.db(), entry, &native);
    let Some(bundle) = result.bundle else {
        let resolver = session.resolver();
        let _ = write!(err, "{}", fai_driver::render_diagnostics(&result.diagnostics, &resolver));
        return EXIT_COMPILE_ERROR;
    };

    let bundle_path = match write_bundle_file(&bundle) {
        Ok(path) => path,
        Err(error) => {
            let _ = writeln!(err, "error: {error}");
            return EXIT_WORKSPACE;
        }
    };
    let exit = spawn_worker(&bundle_path, program_args, &[], err);
    let _ = std::fs::remove_file(&bundle_path);
    exit
}

/// Spawns the `__run-worker` subprocess on `bundle_path` with inherited stdio,
/// applying any `env` (e.g. resource limits). Returns the program's exit code.
fn spawn_worker(
    bundle_path: &std::path::Path,
    program_args: &[String],
    env: &[(&str, String)],
    err: &mut dyn Write,
) -> i32 {
    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            let _ = writeln!(err, "error: cannot locate the fai executable: {error}");
            return EXIT_WORKSPACE;
        }
    };
    let mut command = fai_driver::candidate::worker_command(bundle_path).unwrap_or_else(|| {
        let mut command = std::process::Command::new(exe);
        command.arg("__run-worker").arg(bundle_path).arg("--").args(program_args);
        command
    });
    for (key, value) in env {
        command.env(key, value);
    }
    match command.status() {
        Ok(status) => status.code().unwrap_or(EXIT_CRASH),
        Err(error) => {
            let _ = writeln!(err, "error: failed to start the run worker: {error}");
            EXIT_WORKSPACE
        }
    }
}

/// Serializes a run bundle to a unique temp file (JSON), returning its path.
#[cfg(feature = "rust-reference")]
fn write_bundle_file(bundle: &fai_driver::WireBundle) -> Result<PathBuf, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "fai-run-bundle-{}-{}.json",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let json = serde_json::to_vec(bundle).map_err(|e| format!("serializing run bundle: {e}"))?;
    std::fs::write(&path, json).map_err(|e| format!("writing run bundle: {e}"))?;
    Ok(path)
}

/// The worker side of `fai run`: reads a serialized bundle, JIT-compiles it, and
/// runs it in this process, returning the program's exit code.
#[cfg(feature = "rust-reference")]
fn run_worker(bundle_path: &Utf8Path, program_args: &[String], err: &mut dyn Write) -> i32 {
    let bytes = match std::fs::read(bundle_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = writeln!(err, "error: failed to read run bundle {bundle_path}: {error}");
            return EXIT_WORKSPACE;
        }
    };
    let bundle: fai_driver::WireBundle = match fai_driver::bundle_from_slice(&bytes) {
        Ok(bundle) => bundle,
        Err(error) => {
            let _ = writeln!(err, "error: malformed run bundle: {error}");
            return EXIT_WORKSPACE;
        }
    };
    fai_driver::jit_run_bundle_with_args(&bundle, program_args)
}

/// Maps a clap `QueryCommand` to the driver's `QueryRequest`. Commands outside
/// M2's scope map to `Unsupported`.
fn to_request(sub: &QueryCommand) -> QueryRequest {
    match sub {
        QueryCommand::Symbols => QueryRequest::Symbols { module: None, limit: None },
        QueryCommand::Def { target } => QueryRequest::Def { target: target.clone() },
        QueryCommand::Refs { target } => QueryRequest::Refs { target: target.clone(), limit: None },
        QueryCommand::Type { target } => QueryRequest::Type { target: target.clone() },
        QueryCommand::Docs { target } => QueryRequest::Docs { target: target.clone() },
        QueryCommand::Outline { target } => QueryRequest::Outline { target: target.clone() },
        QueryCommand::Api { module } => QueryRequest::Api { module: module.clone() },
        QueryCommand::Dependents { target, transitive } => QueryRequest::Dependents {
            target: target.clone(),
            transitive: *transitive,
            limit: None,
        },
        QueryCommand::Callers { symbol } => QueryRequest::Callers { target: symbol.clone() },
        QueryCommand::Callees { symbol } => QueryRequest::Callees { target: symbol.clone() },
        QueryCommand::Caps { symbol } => QueryRequest::Caps { target: symbol.clone() },
        QueryCommand::Search { pattern } => {
            QueryRequest::Search { pattern: pattern.clone(), limit: None }
        }
    }
}

/// Renders a hard driver error and returns the workspace exit code.
fn emit_error(
    error: &DriverError,
    format: MessageFormat,
    color: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let rendered = fai_driver::render_workspace_error(
        error,
        RenderOpts { format: to_output_format(format), color },
    );
    let _ = out.write_all(rendered.stdout.as_bytes());
    let _ = err.write_all(rendered.stderr.as_bytes());
    rendered.exit
}

/// The default output format for a command (`json` for `query`, else `human`).
fn default_format(command: &Command) -> MessageFormat {
    match command {
        Command::Query { .. } => MessageFormat::Json,
        _ => MessageFormat::Human,
    }
}

/// Maps the CLI message format onto the driver's output format.
fn to_output_format(format: MessageFormat) -> OutputFormat {
    match format {
        MessageFormat::Json => OutputFormat::Json,
        MessageFormat::Human => OutputFormat::Human,
    }
}

/// Resolves the workspace root from `--project`, defaulting to the current dir,
/// and makes it absolute (so the client and daemon agree on the endpoint).
fn workspace_root(project: Option<Utf8PathBuf>) -> Result<Utf8PathBuf, DriverError> {
    match project {
        Some(path) if path.is_absolute() => Ok(path),
        Some(path) => Ok(current_directory()?.join(path)),
        None => Ok(fai_driver::discover_project_root(&current_directory()?)),
    }
}

fn current_directory() -> Result<Utf8PathBuf, DriverError> {
    std::env::current_dir()
        .map_err(|source| DriverError::Io { path: Utf8PathBuf::from("."), source })
        .and_then(|path| {
            Utf8PathBuf::from_path_buf(path)
                .map_err(|path| DriverError::NonUtf8Path(path.to_string_lossy().into_owned()))
        })
}

fn selected_file(command: &Command) -> Option<&Utf8Path> {
    match command {
        Command::Check(args) => args.path.as_deref(),
        Command::Fmt(args) => args.path.as_deref(),
        Command::Test(args) => args.path.as_deref(),
        Command::Build(args) if !args.path.as_str().is_empty() => Some(&args.path),
        Command::Run(args) if !args.path.as_str().is_empty() => Some(&args.path),
        _ => None,
    }
}

fn command_root(parsed: &Cli) -> Result<Utf8PathBuf, DriverError> {
    if parsed.global.project.is_none()
        && let Some(file) = selected_file(&parsed.command)
    {
        let file = current_directory()?.join(file);
        if file.is_file()
            && let Some(parent) = file.parent()
        {
            return Ok(fai_driver::discover_project_root(parent));
        }
    }
    workspace_root(parsed.global.project.clone())
}

fn standalone<'a>(
    global: &GlobalArgs,
    root: &Utf8Path,
    path: Option<&'a Utf8Path>,
) -> Option<&'a Utf8Path> {
    if global.project.is_none() && !root.join("fai.toml").is_file() {
        path.filter(|path| path.is_file())
    } else {
        None
    }
}

fn absolute_selections(command: &mut Command, cwd: &Utf8Path) {
    let absolute = |path: &mut Utf8PathBuf| {
        if !path.as_str().is_empty() && !path.is_absolute() {
            *path = cwd.join(&*path);
        }
    };
    match command {
        Command::Check(args) => {
            if let Some(path) = &mut args.path {
                absolute(path);
            }
        }
        Command::Fmt(args) => {
            if let Some(path) = &mut args.path {
                absolute(path);
            }
        }
        Command::Test(args) => {
            if let Some(path) = &mut args.path {
                absolute(path);
            }
        }
        Command::Build(args) => absolute(&mut args.path),
        Command::Run(args) => absolute(&mut args.path),
        _ => {}
    }
}

/// Decides whether to colorize, honoring `--color`, `NO_COLOR`, and the tty.
fn use_color(choice: ColorChoice) -> bool {
    match choice {
        ColorChoice::Always => true,
        ColorChoice::Never => false,
        ColorChoice::Auto => {
            std::env::var_os("NO_COLOR").is_none() && std::io::stdout().is_terminal()
        }
    }
}

/// Installs a stderr tracing subscriber at a verbosity-derived level.
fn init_tracing(verbose: u8, quiet: bool) {
    let level = if quiet {
        "error"
    } else {
        match verbose {
            0 => "warn",
            1 => "info",
            2 => "debug",
            _ => "trace",
        }
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(level));
    let _ =
        tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submitted_command_errors_keep_the_json_envelope() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = emit_error(
            &DriverError::CommandOutcomeUnknown("disconnected".into()),
            MessageFormat::Json,
            false,
            &mut out,
            &mut err,
        );
        assert_eq!(code, EXIT_WORKSPACE);
        let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["ok"], false);
        assert_eq!(value["diagnostics"][0]["code"], "FAI0008");
        assert!(err.is_empty());
    }

    fn run_capture(args: &[&str]) -> (i32, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run(args.iter().copied(), &mut out, &mut err);
        (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    }

    #[test]
    fn help_goes_to_stdout_exit_zero() {
        let (code, out, _err) = run_capture(&["fai", "--help"]);
        assert_eq!(code, EXIT_OK);
        assert!(out.contains("Usage"));
        assert!(out.contains("check"));
        assert!(out.contains("query"));
    }

    #[test]
    fn version_goes_to_stdout_exit_zero() {
        let (code, out, _err) = run_capture(&["fai", "--version"]);
        assert_eq!(code, EXIT_OK);
        assert!(out.contains("fai"));
    }

    #[test]
    fn build_info_reports_the_complete_identity_without_a_workspace() {
        let (code, out, err) = run_capture(&["fai", "build-info", "-C", "/missing/fai/workspace"]);
        assert_eq!(code, 0, "{err}");
        let info: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(info["schemaVersion"], 1);
        assert_eq!(info["toolBuildId"], fai_driver::running_tool_id());
        assert_eq!(info["sourceId"].as_str().unwrap().len(), 64);
        assert!(info["nativeLibraries"].is_array());
    }

    #[test]
    fn unknown_command_is_usage_error() {
        let (code, _out, err) = run_capture(&["fai", "frobnicate"]);
        assert_eq!(code, EXIT_USAGE);
        assert!(!err.is_empty());
    }

    #[test]
    fn no_args_shows_help_as_usage_error() {
        let (code, _out, err) = run_capture(&["fai"]);
        assert_eq!(code, EXIT_USAGE);
        assert!(err.contains("Usage"));
    }

    fn workspace_with(name: &str, file: &str, contents: &str) -> String {
        #[cfg(not(feature = "rust-reference"))]
        {
            static COMPILER: std::sync::Once = std::sync::Once::new();
            COMPILER.call_once(|| {
                let client = std::env::var_os("FAI_BOOTSTRAP_TEST_CLIENT").expect(
                    "set FAI_BOOTSTRAP_TEST_CLIENT to the client from scripts/compiler.py ensure",
                );
                let root = std::path::Path::new(&client).parent().unwrap().parent().unwrap();
                fai_driver::candidate::activate_at(root).expect("matching Fai installation");
            });
        }
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(file), contents).unwrap();
        dir.to_str().unwrap().to_owned()
    }

    #[test]
    fn check_clean_workspace_succeeds() {
        let dir = workspace_with("fai-cli-check-clean", "Ok.fai", "module Ok\nlet x = 1");
        let (code, out, _err) =
            run_capture(&["fai", "check", "--no-daemon", "-C", &dir, "--message-format=json"]);
        assert_eq!(code, EXIT_OK);
        let value: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
        assert_eq!(value["schemaVersion"], 1);
        assert_eq!(value["ok"], true);
        assert_eq!(value["diagnostics"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn check_reports_syntax_errors() {
        let dir = workspace_with("fai-cli-check-bad", "Bad.fai", "module");
        let (code, out, _err) =
            run_capture(&["fai", "check", "--no-daemon", "-C", &dir, "--message-format=json"]);
        assert_eq!(code, EXIT_FAILURES);
        let value: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
        assert_eq!(value["ok"], false);
        assert_eq!(value["diagnostics"][0]["code"], "FAI1022");
    }

    #[test]
    fn fmt_check_reports_drift() {
        let dir = workspace_with("fai-cli-fmt-check", "Drift.fai", "module Drift\nlet   x=1");
        let (code, out, _err) = run_capture(&[
            "fai",
            "fmt",
            "--no-daemon",
            "-C",
            &dir,
            "--check",
            "--message-format=json",
        ]);
        assert_eq!(code, EXIT_FAILURES);
        let value: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
        assert_eq!(value["changed"][0], "Drift.fai");
        // `--check` must not rewrite the file.
        let on_disk = std::fs::read_to_string(
            std::env::temp_dir().join("fai-cli-fmt-check").join("Drift.fai"),
        )
        .unwrap();
        assert_eq!(on_disk, "module Drift\nlet   x=1");
    }

    #[test]
    fn fmt_rewrites_files_in_place() {
        let dir = workspace_with("fai-cli-fmt-write", "W.fai", "module W\nlet   x=1");
        let (code, _out, _err) =
            run_capture(&["fai", "fmt", "--no-daemon", "-C", &dir, "--message-format=json"]);
        assert_eq!(code, EXIT_OK);
        let on_disk =
            std::fs::read_to_string(std::env::temp_dir().join("fai-cli-fmt-write").join("W.fai"))
                .unwrap();
        assert_eq!(on_disk, "module W\n\nlet x = 1\n");
    }
}
