//! The per-workspace daemon and its thin client.
//!
//! The daemon ([`serve`]) holds one warm [`fai_driver::Session`] and serves
//! framed MessagePack JSON-RPC requests over a per-workspace endpoint
//! ([`mod@transport`]). The [`Client`] connects to (or spawns) it and exchanges
//! [`mod@protocol`] messages. The free functions here are the high-level surface
//! the CLI's routing layer uses: run a command warm, or manage the daemon's
//! lifecycle. Every entry point degrades gracefully — callers fall back to
//! in-process execution when the daemon is unreachable.

mod client;
mod control;
pub mod protocol;
mod server;
mod tap;
mod transport;

use std::io::Write;
use std::path::PathBuf;

use camino::Utf8Path;
use fai_driver::{CommandSpec, DirtyFile, RenderOpts, Rendered};

pub use client::{Client, DaemonError, connect_or_spawn};
pub use protocol::StatusInfo;
pub use server::serve;

use crate::protocol::TestRequest;

/// Runs a command through the workspace daemon (spawning one if needed),
/// returning its rendered output.
pub fn run_command(
    root: &Utf8Path,
    spec: CommandSpec,
    opts: RenderOpts,
    dirty: Vec<DirtyFile>,
    log: Option<PathBuf>,
) -> Result<Rendered, DaemonError> {
    run_command_in_context(root, spec, opts, dirty, log, fai_driver::ProjectOptions::default())
}

/// Runs a command in a shared or personal project context of the workspace daemon.
pub fn run_command_in_context(
    root: &Utf8Path,
    spec: CommandSpec,
    opts: RenderOpts,
    dirty: Vec<DirtyFile>,
    log: Option<PathBuf>,
    project: fai_driver::ProjectOptions,
) -> Result<Rendered, DaemonError> {
    let mut client = connect_or_spawn(root, log)?;
    client.command_in_context(spec, opts, dirty, project)
}

/// Runs a program under daemon supervision (spawning the daemon if needed),
/// streaming the worker's output to `out`/`err`, and returns its exit code.
pub fn run(
    root: &Utf8Path,
    path: &str,
    args: &[String],
    log: Option<PathBuf>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, DaemonError> {
    run_in_context(root, path, args, log, out, err, fai_driver::ProjectOptions::default())
}

/// Runs a program against the requested shared or personal project context.
pub fn run_in_context(
    root: &Utf8Path,
    path: &str,
    args: &[String],
    log: Option<PathBuf>,
    out: &mut dyn Write,
    err: &mut dyn Write,
    project: fai_driver::ProjectOptions,
) -> Result<i32, DaemonError> {
    let mut client = connect_or_spawn(root, log)?;
    client.stream_run_in_context(path, args, out, err, project)
}

/// Runs `example`/`forall` contracts under daemon supervision (spawning the
/// daemon if needed), streaming live per-contract lines to `out` and returning
/// the run's exit code.
#[allow(clippy::too_many_arguments)]
pub fn test(
    root: &Utf8Path,
    path: Option<&Utf8Path>,
    r#match: Option<&str>,
    seed: Option<i64>,
    count: Option<i64>,
    max_size: Option<i64>,
    opts: RenderOpts,
    log: Option<PathBuf>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, DaemonError> {
    test_in_context(
        root,
        path,
        r#match,
        seed,
        count,
        max_size,
        opts,
        log,
        out,
        err,
        fai_driver::ProjectOptions::default(),
        None,
        fai_driver::TestOptions::default(),
    )
}

/// Runs contracts against a selected shared or personal project context.
#[allow(clippy::too_many_arguments)]
pub fn test_in_context(
    root: &Utf8Path,
    path: Option<&Utf8Path>,
    r#match: Option<&str>,
    seed: Option<i64>,
    count: Option<i64>,
    max_size: Option<i64>,
    opts: RenderOpts,
    log: Option<PathBuf>,
    out: &mut dyn Write,
    err: &mut dyn Write,
    project: fai_driver::ProjectOptions,
    junit: Option<&mut Option<String>>,
    options: fai_driver::TestOptions,
) -> Result<i32, DaemonError> {
    let mut client = connect_or_spawn(root, log)?;
    let request = TestRequest {
        list: options.list,
        deny_focused: options.deny_focused,
        junit: junit.is_some(),
        project,
        path: path.map(|p| p.as_str().to_owned()),
        r#match: r#match.map(str::to_owned),
        seed,
        count,
        max_size,
        opts,
        dirty: Vec::new(),
    };
    client.stream_test(request, out, err, junit)
}

/// Streams a JSON decode of this workspace's daemon traffic to `out` (one frame
/// per line), spawning a daemon if none is running, until the connection closes
/// (the client is interrupted, or the daemon shuts down). A readiness notice is
/// written to `err` once the subscription is live.
pub fn tap(
    root: &Utf8Path,
    log: Option<PathBuf>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), DaemonError> {
    let mut client = connect_or_spawn(root, log)?;
    client.tap(out, err)
}

/// Returns the daemon's status, or `None` if no daemon is running for `root`.
pub fn status(root: &Utf8Path, log: Option<PathBuf>) -> Result<Option<StatusInfo>, DaemonError> {
    match client::try_connect(root, log)? {
        Some(mut client) => client.status().map(Some),
        None => Ok(None),
    }
}

/// Ensures a daemon is running for `root` (idempotent).
pub fn start(root: &Utf8Path, log: Option<PathBuf>) -> Result<(), DaemonError> {
    // `connect_or_spawn` both connects and spawns as needed; we don't keep the
    // connection (it closes on drop, which the daemon tolerates).
    connect_or_spawn(root, log).map(drop)
}

/// Stops the daemon for `root`, returning whether one was running.
///
/// Synchronous: the daemon acknowledges shutdown before it unlinks its socket and
/// exits, so we then block until its endpoint refuses connections. This way a
/// caller — notably [`restart`] — sees a true stop and a following spawn binds a
/// genuinely fresh daemon rather than reattaching to the dying one.
pub fn stop(root: &Utf8Path, log: Option<PathBuf>) -> Result<bool, DaemonError> {
    match client::try_connect(root, log)? {
        Some(mut client) => {
            client.shutdown()?;
            client::wait_until_unreachable(root);
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Restarts the daemon for `root`.
pub fn restart(root: &Utf8Path, log: Option<PathBuf>) -> Result<(), DaemonError> {
    let _ = stop(root, log.clone())?;
    start(root, log)
}
