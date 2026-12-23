//! The daemon: one warm [`Session`] serving framed requests over the endpoint.
//!
//! Connections are handled on per-connection threads. Read commands run
//! concurrently: the session lock is held only briefly — to sync inputs to disk
//! and clone a read snapshot — and the command itself runs off-lock on that
//! snapshot ([`with_fresh_snapshot`]). Snapshots are independent database handles
//! that share salsa's storage and memoization, so distinct requests execute in
//! parallel; salsa cancels any outstanding snapshot when an input is mutated, so
//! an in-flight read that a concurrent edit cancels is retried on the new
//! revision (cancel-and-retry). `run`/`test` supervision is intentionally
//! off-lock, and their long workers run after the snapshot is dropped so an edit
//! is never blocked behind them. The daemon shuts down on an explicit `Shutdown`
//! request or after an idle period, unlinking its socket on the way out.

use std::io::{Read, Write};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use camino::{Utf8Path, Utf8PathBuf};
#[cfg(feature = "rust-reference")]
use fai_driver::{ContractEvent, EXIT_FAILURES, EXIT_INTERNAL, EXIT_OK, TestPlan, WireBundle};
use fai_driver::{
    DirtyFile, OutputFormat, RenderOpts, Rendered, Session, TestConfig, catch_cancellation,
    run_command,
};
use interprocess::TryClone;
use interprocess::local_socket::Stream;
use wait_timeout::ChildExt;

use crate::idle::{IdleTimer, RequestActivity};
use crate::protocol::{
    CommandRequest, InitResult, OutputStream, PROTOCOL_VERSION, Request, Response, RunRequest,
    ServerMessage, StatusInfo, TapDirection, TapFrame, TestRequest, frame_to_json, read_frame,
    write_frame,
};
use crate::tap::TapRegistry;
use crate::transport::{self, BindError};

/// Exit code when a supervised run exceeds its time limit.
const TIMEOUT_EXIT: i32 = 124;
/// Exit code when a supervised run terminates abnormally (e.g. a signal).
const CRASH_EXIT: i32 = 134;
/// Exit code when a program fails to compile.
const COMPILE_ERROR_EXIT: i32 = 4;
/// Default wall-clock limit for a supervised run.
const DEFAULT_RUN_TIMEOUT_MS: u64 = 300_000;

/// The compiler version this daemon serves.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Default idle lifetime before the daemon shuts itself down.
const DEFAULT_IDLE_SECS: u64 = 600;

/// Default cap on the warm database's in-memory native-object cache (number of
/// `object_code` blobs; 0 = unbounded). Overridable via `FAI_DAEMON_OBJECT_CACHE`.
#[cfg(feature = "rust-reference")]
const DEFAULT_OBJECT_CACHE: usize = 1024;

/// The configured native-object cache cap (see [`DEFAULT_OBJECT_CACHE`]).
#[cfg(feature = "rust-reference")]
fn object_cache_capacity() -> usize {
    std::env::var("FAI_DAEMON_OBJECT_CACHE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_OBJECT_CACHE)
}

/// Shared daemon state.
struct Daemon {
    /// The warm workspace session. The mutex is held only briefly — to sync
    /// inputs to disk and clone a read snapshot — and the command itself runs
    /// off-lock on that snapshot, so distinct read requests are served
    /// concurrently. (A `RwLock` is not an option: `Session` owns a salsa
    /// database, which is `Send` but not `Sync`, so it cannot be shared as `&T`
    /// across threads; concurrency comes from per-request cloned handles, not
    /// from shared borrows.)
    session: Mutex<std::collections::BTreeMap<bool, Session>>,
    root: Utf8PathBuf,
    start: Instant,
    /// Full request lifetimes, including workers and final response streaming.
    activity: IdleTimer,
    socket_path: Option<PathBuf>,
    idle: Duration,
    /// Latency profiling for served `Command` requests (the compile path:
    /// check/query/fmt/build): how many, their total processing time, and the
    /// slowest single one. `run` is excluded (it is dominated by the user
    /// program's own execution in the worker, not daemon work).
    commands: AtomicU64,
    command_micros_total: AtomicU64,
    command_micros_max: AtomicU64,
    /// Read commands executing off-lock right now, and the peak ever observed.
    /// The peak is reported in `daemon status` as evidence that reads run
    /// concurrently (a peak > 1 means two requests overlapped).
    in_flight: AtomicU64,
    max_in_flight: AtomicU64,
    /// Live `tap` subscribers and the next connection id to hand out.
    taps: TapRegistry,
    conn_seq: AtomicU64,
}

impl Daemon {
    /// Records that a `Command` was processed in `elapsed`.
    fn record_command(&self, elapsed: Duration) {
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        self.commands.fetch_add(1, Ordering::Relaxed);
        self.command_micros_total.fetch_add(micros, Ordering::Relaxed);
        self.command_micros_max.fetch_max(micros, Ordering::Relaxed);
    }

    /// Runs an off-lock read `f`, accounting it in the concurrency gauge and
    /// catching a salsa cancellation (returns `None` so the caller retries on a
    /// fresh snapshot). The gauge is balanced even if `f` propagates a non-cancel
    /// panic (the guard decrements on unwind).
    fn run_read<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        let current = self.in_flight.fetch_add(1, Ordering::Relaxed) + 1;
        self.max_in_flight.fetch_max(current, Ordering::Relaxed);
        let _guard = InFlightGuard(&self.in_flight);
        test_hold();
        catch_cancellation(AssertUnwindSafe(f))
    }
}

/// Decrements the in-flight gauge when an off-lock read finishes or unwinds.
struct InFlightGuard<'a>(&'a AtomicU64);

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A test-only artificial delay (`FAI_DAEMON_TEST_HOLD_MS`) inserted into the
/// off-lock read region so a test can deterministically force concurrent reads
/// to overlap (and observe `max_in_flight` > 1). Unset/zero in production.
fn test_hold() {
    if let Some(ms) = std::env::var("FAI_DAEMON_TEST_HOLD_MS").ok().and_then(|v| v.parse().ok())
        && ms > 0
    {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// Locks the session (for a sync or a snapshot), recovering from a poisoned lock.
/// Held only briefly: the actual command runs off-lock on the cloned snapshot.
fn lock_session(daemon: &Daemon) -> MutexGuard<'_, std::collections::BTreeMap<bool, Session>> {
    daemon.session.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Syncs the workspace to disk once (exclusive), then runs the read `f` on a
/// consistent off-lock snapshot, retrying if a concurrent edit cancels it.
///
/// A no-op sync does not bump the salsa revision, so it never cancels concurrent
/// reads; only a real input change does. Retries deliberately do **not** re-sync:
/// the edit that cancelled us is already in the shared storage, and skipping the
/// re-scan keeps a side-effecting command (`fmt`/`build` writing to disk) from
/// observing its own writes on a retry.
fn with_fresh_snapshot<T>(
    daemon: &Daemon,
    dirty: &[DirtyFile],
    project: &fai_driver::ProjectOptions,
    opts: Option<RenderOpts>,
    f: impl Fn(&Session) -> T,
) -> Result<T, Rendered> {
    let render_error = |error: fai_driver::DriverError| match opts {
        Some(opts) => fai_driver::render_workspace_error(&error, opts),
        None => sync_error(&error.to_string()),
    };
    let prepared = Session::prepare_update(daemon.root.clone(), dirty, project.clone())
        .map_err(&render_error)?;
    {
        let mut sessions = lock_session(daemon);
        match sessions.entry(project.no_local) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                let session = Session::open_prepared(prepared).map_err(&render_error)?;
                #[cfg(feature = "rust-reference")]
                let session = {
                    let mut session = session;
                    session.set_object_cache_capacity(object_cache_capacity());
                    session
                };
                entry.insert(session);
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                entry.get_mut().apply_prepared(prepared).map_err(&render_error)?
            }
        }
    }
    Ok(with_snapshot(daemon, project.no_local, f))
}

/// Runs the read `f` on an off-lock snapshot taken under a read lock (no sync),
/// retrying if a concurrent edit cancels it. For follow-up reads (e.g. rendering
/// a `test` report) that must reflect the current revision without re-scanning.
fn with_snapshot<T>(daemon: &Daemon, no_local: bool, f: impl Fn(&Session) -> T) -> T {
    loop {
        let snapshot = lock_session(daemon)
            .get(&no_local)
            .expect("context prepared before snapshot")
            .snapshot();
        if let Some(value) = daemon.run_read(|| f(&snapshot)) {
            return value;
        }
        // Cancelled by a concurrent edit; the snapshot drops here, then retry.
    }
}

/// Runs the daemon for `root`. Returns when the listener cannot be created or the
/// workspace cannot be opened; otherwise it serves until shutdown (which exits the
/// process). A lost spawn race (another daemon already bound) returns `Ok(())`.
pub fn serve(root: Utf8PathBuf) -> std::io::Result<()> {
    detach_from_terminal();

    let listener = match transport::bind(&root) {
        Ok(listener) => listener,
        Err(BindError::AlreadyRunning) => return Ok(()),
        Err(BindError::Io(error)) => return Err(error),
    };

    if !root.is_dir() {
        return Err(std::io::Error::other("workspace root is not a directory"));
    }

    let idle = Duration::from_secs(
        std::env::var("FAI_DAEMON_IDLE_TIMEOUT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_IDLE_SECS),
    );

    let daemon = Arc::new(Daemon {
        session: Mutex::new(std::collections::BTreeMap::new()),
        root: root.clone(),
        start: Instant::now(),
        activity: IdleTimer::new(Instant::now()),
        socket_path: transport::socket_path(&root),
        idle,
        commands: AtomicU64::new(0),
        command_micros_total: AtomicU64::new(0),
        command_micros_max: AtomicU64::new(0),
        in_flight: AtomicU64::new(0),
        max_in_flight: AtomicU64::new(0),
        taps: TapRegistry::default(),
        conn_seq: AtomicU64::new(0),
    });

    spawn_idle_watchdog(Arc::clone(&daemon));

    loop {
        match transport::accept(&listener) {
            Ok(stream) => {
                let daemon = Arc::clone(&daemon);
                let id = daemon.conn_seq.fetch_add(1, Ordering::Relaxed);
                // Requests lower and compile on this thread before their work
                // reaches the pool; use its compiler-sized stack budget here too.
                if let Err(error) = std::thread::Builder::new()
                    .name("fai-client".into())
                    .stack_size(64 * 1024 * 1024)
                    .spawn(move || handle_connection(stream, &daemon, id))
                {
                    eprintln!("could not start daemon request thread: {error}");
                }
            }
            // A failed accept is transient; keep serving.
            Err(_) => continue,
        }
    }
}

/// Detaches from the controlling terminal so a terminal hangup can't kill the
/// daemon (Unix). A no-op elsewhere; the client also spawns us detached.
fn detach_from_terminal() {
    #[cfg(unix)]
    {
        // Already-a-session-leader is fine; ignore the error.
        let _ = nix::unistd::setsid();
    }
}

/// Periodically shuts the daemon down once it has been idle past its limit.
fn spawn_idle_watchdog(daemon: Arc<Daemon>) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(5));
            daemon.activity.expire_if_idle(daemon.idle, || shutdown(&daemon));
        }
    });
}

/// Unlinks the socket and exits the process.
fn shutdown(daemon: &Daemon) -> ! {
    if let Some(path) = &daemon.socket_path {
        let _ = std::fs::remove_file(path);
    }
    // Process exit bypasses destructors. Release idle compiler processes and
    // their private staging directories while the workspace is still available.
    if fai_driver::candidate::active() {
        for session in lock_session(daemon).values() {
            fai_driver::candidate::close_idle(session);
        }
    }
    std::process::exit(0);
}

/// One connection: the framed stream plus the context needed to mirror every
/// frame to `tap` subscribers. All reads and writes on a served connection go
/// through [`Conn::read`]/[`Conn::send`], so the tap feed sees the complete
/// traffic without each call site remembering to broadcast.
struct Conn<'a> {
    stream: Stream,
    requests: Receiver<std::io::Result<Request>>,
    disconnected: Arc<AtomicBool>,
    daemon: &'a Daemon,
    /// This connection's id, stamped onto every tapped frame.
    id: u64,
}

impl<'a> Conn<'a> {
    fn new(stream: Stream, daemon: &'a Daemon, id: u64) -> std::io::Result<Self> {
        let mut reader = stream.try_clone()?;
        let (tx, requests) = mpsc::sync_channel(1);
        let disconnected = Arc::new(AtomicBool::new(false));
        let closed = disconnected.clone();
        std::thread::spawn(move || {
            loop {
                let request = read_frame(&mut reader);
                let ended = request.is_err();
                if ended {
                    closed.store(true, Ordering::Release);
                }
                if tx.send(request).is_err() || ended {
                    break;
                }
            }
        });
        Ok(Self { stream, requests, disconnected, daemon, id })
    }

    /// Reads one request, mirroring it to any tap subscribers as inbound.
    fn read(&mut self) -> std::io::Result<Request> {
        let request = self.requests.recv().map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "client disconnected")
        })??;
        self.broadcast(TapDirection::Inbound, &request);
        Ok(request)
    }

    /// Writes one server message, mirroring it to any tap subscribers as
    /// outbound (before the write, so a tap sees it even if the client has gone).
    fn send(&mut self, message: &ServerMessage) -> std::io::Result<()> {
        self.broadcast(TapDirection::Outbound, message);
        let result = write_frame(&mut self.stream, message);
        if result.is_err() {
            self.disconnected.store(true, Ordering::Release);
        }
        result
    }

    /// Offers a frame to tap subscribers. Decoding to JSON is skipped entirely
    /// when no tap is attached (the common case), so the served path pays only a
    /// relaxed atomic load.
    fn broadcast<T: serde::Serialize>(&self, direction: TapDirection, message: &T) {
        if self.daemon.taps.is_empty() {
            return;
        }
        let frame = TapFrame { conn: self.id, direction, json: frame_to_json(message) };
        self.daemon.taps.broadcast(&frame);
    }
}

impl Drop for Conn<'_> {
    fn drop(&mut self) {
        self.disconnected.store(true, Ordering::Release);
    }
}

/// Serves requests on one connection until it closes (or a shutdown is
/// requested, which exits the process).
fn handle_connection(stream: Stream, daemon: &Daemon, id: u64) {
    let Ok(mut conn) = Conn::new(stream, daemon, id) else {
        return;
    };
    loop {
        let request = match conn.read() {
            Ok(request) => request,
            // EOF or a malformed frame ends the connection.
            Err(_) => return,
        };
        let activity = daemon.activity.begin();

        // `run` streams `$/output` frames before its terminal result.
        if let Request::Run(request) = request {
            if handle_run(&mut conn, &request).is_err() {
                return;
            }
            continue;
        }

        // `test` streams `$/testEvent` frames before its terminal result.
        if let Request::Test(request) = request {
            if handle_test(&mut conn, &request).is_err() {
                return;
            }
            continue;
        }

        // `tap` turns this connection into a passive subscriber and never returns
        // to the request loop.
        if matches!(request, Request::Tap) {
            subscribe_and_stream(&mut conn, activity);
            return;
        }

        let response = match request {
            Request::Initialize(params) => {
                if crate::protocol::compatible(
                    params.protocol_version,
                    &params.compiler_version,
                    &params.compiler_build_id,
                ) {
                    Response::Initialized(InitResult {
                        protocol_version: PROTOCOL_VERSION,
                        compiler_version: VERSION.to_owned(),
                        compiler_build_id: fai_driver::running_tool_id().to_owned(),
                    })
                } else {
                    Response::Error(format!(
                        "compiler mismatch: daemon {VERSION}/{PROTOCOL_VERSION}/{}, client {}/{}/{}",
                        fai_driver::running_tool_id(),
                        params.compiler_version,
                        params.protocol_version,
                        params.compiler_build_id
                    ))
                }
            }
            Request::Command(command) => {
                let started = Instant::now();
                let rendered = run(daemon, command);
                daemon.record_command(started.elapsed());
                Response::Command(rendered)
            }
            Request::Status => Response::Status(StatusInfo {
                pid: std::process::id(),
                compiler_version: VERSION.to_owned(),
                compiler_build_id: fai_driver::running_tool_id().to_owned(),
                protocol_version: PROTOCOL_VERSION,
                uptime_secs: daemon.start.elapsed().as_secs(),
                commands_served: daemon.commands.load(Ordering::Relaxed),
                command_micros_total: daemon.command_micros_total.load(Ordering::Relaxed),
                command_micros_max: daemon.command_micros_max.load(Ordering::Relaxed),
                max_concurrency: daemon.max_in_flight.load(Ordering::Relaxed),
            }),
            Request::Run(_) | Request::Test(_) | Request::Tap => {
                unreachable!("handled above")
            }
            // A credited read can finish just after its worker exits. Discard
            // that late input rather than contaminating the next response.
            Request::Input(_) | Request::InputEof => continue,
            Request::Shutdown => {
                let _ = conn.send(&ServerMessage::Result(Response::Ok));
                shutdown(daemon);
            }
            Request::Exit => return,
        };

        if conn.send(&ServerMessage::Result(response)).is_err() {
            return;
        }
    }
}

/// Subscribes this connection to the tap feed and streams decoded frames until
/// the client disconnects.
///
/// The subscription is registered, then acknowledged with [`Response::Ok`]
/// *before* streaming begins, so a client that waits for the ack is guaranteed
/// to observe every frame produced after it — there is no window where traffic
/// slips past a not-yet-registered tap. Tap frames are written directly (not via
/// [`Conn::send`]) so the feed never echoes itself.
///
/// An idle tap whose client has vanished is reaped on the next broadcast (its
/// send fails) or when the daemon shuts down.
fn subscribe_and_stream(conn: &mut Conn, activity: RequestActivity<'_>) {
    let frames = conn.daemon.taps.subscribe();
    if write_frame(&mut conn.stream, &ServerMessage::Result(Response::Ok)).is_err() {
        return;
    }
    // The handshake is complete; a passive observer does not keep a daemon alive.
    drop(activity);
    for frame in frames {
        if write_frame(&mut conn.stream, &ServerMessage::TapFrame(frame)).is_err() {
            return;
        }
    }
}

/// Syncs the workspace, applies any dirty-set, and runs a command off-lock on a
/// read snapshot (so concurrent commands run in parallel), retrying if a
/// concurrent edit cancels it.
fn run(daemon: &Daemon, command: CommandRequest) -> Rendered {
    let CommandRequest { spec, opts, dirty, project } = command;
    with_fresh_snapshot(daemon, &dirty, &project, Some(opts), |snapshot| {
        run_command(snapshot, &spec, opts)
    })
    .unwrap_or_else(|rendered| rendered)
}

/// A rendered workspace/IO error (plain text on stderr, exit 3).
fn sync_error(message: &str) -> Rendered {
    Rendered {
        stdout: String::new(),
        stderr: format!("error: {message}\n"),
        exit: fai_driver::EXIT_WORKSPACE,
    }
}

/// Handles a `run` request: build the bundle warm, then supervise an isolated
/// worker, streaming its output and enforcing a timeout. Writes its own
/// `$/output` frames and terminal `RunExit`.
fn handle_run(conn: &mut Conn, request: &RunRequest) -> std::io::Result<()> {
    let (path, notices) = match prepare_run(conn.daemon, request) {
        #[cfg(feature = "rust-reference")]
        Prepared::Bundle(bundle, notices) => match write_bundle(&bundle) {
            Ok(path) => (path, notices),
            Err(message) => {
                conn.send(&ServerMessage::Output {
                    stream: OutputStream::Stderr,
                    chunk: format!("error: {message}\n").into_bytes(),
                })?;
                return conn
                    .send(&ServerMessage::Result(Response::RunExit(fai_driver::EXIT_WORKSPACE)));
            }
        },
        Prepared::Image(path, notices) => (path, notices),
        Prepared::Failed(message) => {
            if !message.is_empty() {
                conn.send(&ServerMessage::Output {
                    stream: OutputStream::Stderr,
                    chunk: message.into_bytes(),
                })?;
            }
            return conn.send(&ServerMessage::Result(Response::RunExit(COMPILE_ERROR_EXIT)));
        }
    };
    if !notices.is_empty() {
        conn.send(&ServerMessage::Output {
            stream: OutputStream::Stderr,
            chunk: notices.into_bytes(),
        })?;
    }

    let exit = supervise(conn, &path, &request.args)?;
    conn.send(&ServerMessage::Result(Response::RunExit(exit)))
}

/// The result of preparing a run: a ready bundle, or rendered failure text.
enum Prepared {
    #[cfg(feature = "rust-reference")]
    Bundle(WireBundle, String),
    Image(tempfile::TempPath, String),
    Failed(String),
}

/// Builds the run bundle on a warm off-lock snapshot (front end), rendering any
/// diagnostics server-side. The snapshot is dropped before the worker runs, so a
/// concurrent edit is never blocked behind the supervised program.
fn prepare_run(daemon: &Daemon, request: &RunRequest) -> Prepared {
    let prepared =
        with_fresh_snapshot(daemon, &request.dirty, &request.project, None, |snapshot| {
            let entry = match snapshot.entry_file(Utf8Path::new(&request.path)) {
                Ok(entry) => entry,
                Err(error) => return Prepared::Failed(format!("error: {error}\n")),
            };
            #[cfg(feature = "rust-reference")]
            if !fai_driver::candidate::active() {
                return prepare_reference(snapshot, entry);
            }
            match fai_driver::candidate::image(snapshot, entry, &request.args) {
                Ok(path) => Prepared::Image(path, package_notices(snapshot)),
                Err(reason) => Prepared::Failed(reason),
            }
        });
    prepared.unwrap_or_else(|rendered| Prepared::Failed(rendered.stderr))
}

#[cfg(feature = "rust-reference")]
fn prepare_reference(snapshot: &Session, entry: fai_driver::SourceFile) -> Prepared {
    if snapshot.is_package_project() {
        let checked = fai_driver::check(snapshot.db(), &[entry]);
        if !checked.ok {
            return Prepared::Failed(checked.render_human(&snapshot.resolver(), false));
        }
    }
    // Native dependencies for user `foreign` functions (from `fai.toml`).
    let native = match snapshot.native_dependencies(entry) {
        Ok(deps) => deps,
        Err(message) => return Prepared::Failed(format!("error: {message}\n")),
    };
    let result = fai_driver::build_run_bundle_with_deps(snapshot.db(), entry, &native);
    match result.bundle {
        Some(bundle) => Prepared::Bundle(bundle, package_notices(snapshot)),
        None => {
            let resolver = snapshot.resolver();
            Prepared::Failed(fai_driver::render_diagnostics(&result.diagnostics, &resolver))
        }
    }
}

/// Handles a `test` request: build the plan warm (on a snapshot), then supervise
/// the isolated worker(s) off-lock, streaming each contract's result as a
/// `$/testEvent`, and finally render the report with its captured coordinates as the
/// terminal `Test` result. The worker execution — the long part — runs off-lock
/// (and after the snapshot is dropped) so the daemon stays responsive and a
/// concurrent edit is never blocked; a crashing contract is a separate process,
/// so the daemon always survives.
fn handle_test(conn: &mut Conn, request: &TestRequest) -> std::io::Result<()> {
    #[cfg(feature = "rust-reference")]
    if !fai_driver::candidate::active() {
        return reference_test(conn, request);
    }
    candidate_test(conn, request)
}

#[cfg(feature = "rust-reference")]
fn reference_test(conn: &mut Conn, request: &TestRequest) -> std::io::Result<()> {
    let (plan, notices) = match prepare_test(conn.daemon, request) {
        Ok(plan) => plan,
        Err(rendered) => {
            if request.junit {
                conn.send(&ServerMessage::JunitReport(fai_driver::junit_error_report(&format!(
                    "{}{}",
                    rendered.stdout, rendered.stderr
                ))))?;
            }
            return conn.send(&ServerMessage::Result(Response::Test(rendered)));
        }
    };
    if !notices.is_empty() {
        conn.send(&ServerMessage::Output {
            stream: OutputStream::Stderr,
            chunk: notices.into_bytes(),
        })?;
    }

    if matches!(request.opts.format, OutputFormat::Human) {
        conn.send(&ServerMessage::Output {
            stream: OutputStream::Stdout,
            chunk: plan.render_header().into_bytes(),
        })?;
    }
    let execution = {
        let mut send_err: std::io::Result<()> = Ok(());
        let results = {
            let mut on_event = |event: &ContractEvent| {
                if send_err.is_ok() {
                    send_err = conn.send(&ServerMessage::TestEvent(Box::new(event.clone())));
                }
            };
            fai_driver::execute_tests(&plan, &mut on_event)
        };
        send_err?;
        results
    };

    let outcome = fai_driver::assemble_execution(&plan, &execution);
    if request.junit {
        conn.send(&ServerMessage::JunitReport(fai_driver::render_junit(&plan, &outcome)))?;
    }
    let rendered = render_test(request, &plan, &outcome);
    conn.send(&ServerMessage::Result(Response::Test(rendered)))
}

/// Builds the test plan on a warm off-lock snapshot (front end). The snapshot is
/// dropped before the worker(s) run, so a concurrent edit is never blocked behind
/// the (potentially long) test execution.
#[cfg(feature = "rust-reference")]
fn prepare_test(daemon: &Daemon, request: &TestRequest) -> Result<(TestPlan, String), Rendered> {
    with_fresh_snapshot(daemon, &request.dirty, &request.project, Some(request.opts), |snapshot| {
        let files = snapshot
            .select_files_checked(request.path.as_deref().map(Utf8Path::new))
            .map_err(|error| fai_driver::render_workspace_error(&error, request.opts))?;
        let mut plan = fai_driver::build_test_plan_with_options(
            snapshot.db(),
            &files,
            request.r#match.as_deref(),
            test_config(request),
            fai_driver::TestOptions { list: request.list, deny_focused: request.deny_focused },
        );
        fai_driver::configure_test_plan(&mut plan, snapshot);
        Ok((plan, package_notices(snapshot)))
    })?
}

fn test_config(request: &TestRequest) -> TestConfig {
    let defaults = TestConfig::default();
    TestConfig {
        seed: request.seed.unwrap_or(defaults.seed),
        trials: request.count.unwrap_or(defaults.trials),
        max_size: request.max_size.unwrap_or(defaults.max_size),
    }
}

fn candidate_test(conn: &mut Conn, request: &TestRequest) -> std::io::Result<()> {
    let prepared = with_fresh_snapshot(
        conn.daemon,
        &request.dirty,
        &request.project,
        Some(request.opts),
        |snapshot| {
            let files =
                snapshot.select_files_checked(request.path.as_deref().map(Utf8Path::new))?;
            let job = fai_driver::prepare_candidate_tests(
                snapshot,
                &files,
                request.r#match.as_deref(),
                test_config(request),
                fai_driver::TestOptions { list: request.list, deny_focused: request.deny_focused },
            )?;
            Ok::<_, fai_driver::DriverError>((job, package_notices(snapshot)))
        },
    );
    let compiled = prepared
        .and_then(|row| row.map_err(|e| fai_driver::render_workspace_error(&e, request.opts)));
    let result = match compiled {
        Ok((job, notices)) => {
            if !notices.is_empty() {
                conn.send(&ServerMessage::Output {
                    stream: OutputStream::Stderr,
                    chunk: notices.into_bytes(),
                })?;
            }
            let mut sent = Ok(());
            let run = job.execute_streamed(&mut |update| {
                if sent.is_err() {
                    return;
                }
                sent = match update {
                    fai_driver::CandidateProgress::Event(event) => {
                        conn.send(&ServerMessage::TestEvent(Box::new(event.clone())))
                    }
                    fai_driver::CandidateProgress::Header(text)
                        if matches!(request.opts.format, OutputFormat::Human) =>
                    {
                        conn.send(&ServerMessage::Output {
                            stream: OutputStream::Stdout,
                            chunk: text.into_bytes(),
                        })
                    }
                    _ => Ok(()),
                };
            });
            sent?;
            run.map_err(|message| sync_error(&message))
        }
        Err(failure) => Err(failure),
    };
    let rendered = match result {
        Err(failure) => {
            if request.junit {
                conn.send(&ServerMessage::JunitReport(fai_driver::junit_error_report(&format!(
                    "{}{}",
                    failure.stdout, failure.stderr
                ))))?;
            }
            failure
        }
        Ok(run) => {
            if request.junit {
                conn.send(&ServerMessage::JunitReport(run.junit()))?;
            }
            run.render(request.opts)
        }
    };
    conn.send(&ServerMessage::Result(Response::Test(rendered)))
}

fn package_notices(session: &Session) -> String {
    let mut text = if session.has_local_overrides() {
        fai_driver::LOCAL_CONTEXT_NOTICE.to_owned()
    } else {
        String::new()
    };
    for notice in session.package_notices() {
        text.push_str(notice);
        text.push('\n');
    }
    text
}

/// Renders the outcome using coordinates captured before worker execution, so a
/// concurrent edit cannot reinterpret old byte spans in new source text.
#[cfg(feature = "rust-reference")]
fn render_test(
    request: &TestRequest,
    plan: &TestPlan,
    outcome: &fai_driver::TestOutcome,
) -> Rendered {
    let exit = if outcome.ok { EXIT_OK } else { EXIT_FAILURES };
    let resolver = &plan.render_spans;
    match request.opts.format {
        OutputFormat::Json => match serde_json::to_string_pretty(&outcome.to_output(resolver)) {
            Ok(json) => Rendered { stdout: format!("{json}\n"), stderr: String::new(), exit },
            Err(error) => Rendered {
                stdout: String::new(),
                stderr: format!("internal error: failed to serialize output: {error}\n"),
                exit: EXIT_INTERNAL,
            },
        },
        OutputFormat::Human => Rendered {
            stdout: outcome.render_human(resolver, request.opts.color),
            stderr: String::new(),
            exit,
        },
    }
}

/// Spawns and supervises the worker, streaming its stdout/stderr as `$/output`
/// and enforcing the wall-clock timeout. Returns the program's exit code.
fn supervise(conn: &mut Conn, bundle_path: &Path, program_args: &[String]) -> std::io::Result<i32> {
    let timeout = run_timeout();
    let cpu_secs = timeout.as_secs().max(1);

    let exe = std::env::current_exe()?;
    let mut command = fai_driver::candidate::worker_command(bundle_path).unwrap_or_else(|| {
        let mut command = Command::new(exe);
        command.arg("__run-worker").arg(bundle_path).arg("--").args(program_args);
        command
    });
    let mut child = command
        .env("FAI_RUN_CPU_SECS", cpu_secs.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let child_stdout = child.stdout.take().expect("piped stdout");
    let child_stderr = child.stderr.take().expect("piped stderr");
    let mut child_stdin = child.stdin.take().expect("piped stdin");
    let (tx, rx) = mpsc::sync_channel::<RunEvent>(8);
    let reader_out = spawn_reader(child_stdout, OutputStream::Stdout, tx.clone());
    let reader_err = spawn_reader(child_stderr, OutputStream::Stderr, tx.clone());
    let (_, empty) = mpsc::channel();
    let requests = std::mem::replace(&mut conn.requests, empty);
    let finished = Arc::new(AtomicBool::new(false));
    let input_finished = finished.clone();
    let input_disconnected = conn.disconnected.clone();
    let input = std::thread::spawn(move || {
        let _ = tx.send(RunEvent::InputReady);
        while !input_finished.load(Ordering::Acquire) && !input_disconnected.load(Ordering::Acquire)
        {
            let request = match requests.recv_timeout(Duration::from_millis(25)) {
                Ok(Ok(request)) => request,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                _ => break,
            };
            let ended = match &request {
                Request::Input(bytes)
                    if !bytes.is_empty() && bytes.len() <= crate::protocol::INPUT_CHUNK_SIZE =>
                {
                    child_stdin.write_all(bytes).is_err()
                }
                Request::InputEof => true,
                _ => {
                    input_disconnected.store(true, Ordering::Release);
                    true
                }
            };
            if tx.send(RunEvent::Input(request)).is_err() || ended {
                break;
            }
            if tx.send(RunEvent::InputReady).is_err() {
                break;
            }
        }
        requests
    });

    // Enforce the timeout off the streaming path so a silent hang is still reaped.
    let (code_tx, code_rx) = mpsc::channel::<i32>();
    let disconnected = conn.disconnected.clone();
    std::thread::spawn(move || {
        let started = Instant::now();
        let code = loop {
            if disconnected.load(Ordering::Acquire) {
                let _ = child.kill();
                let _ = child.wait();
                break CRASH_EXIT;
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                let _ = child.kill();
                let _ = child.wait();
                break TIMEOUT_EXIT;
            }
            match child.wait_timeout(remaining.min(Duration::from_millis(25))) {
                Ok(Some(status)) => break status.code().unwrap_or(CRASH_EXIT),
                Ok(None) => {}
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break CRASH_EXIT;
                }
            }
        };
        finished.store(true, Ordering::Release);
        let _ = code_tx.send(code);
    });

    // Forward output until both pipes reach EOF (the child has exited or was
    // killed). A write failure means the client disconnected.
    let mut failed = None;
    for event in rx {
        let result = match event {
            RunEvent::Output(which, chunk) => {
                conn.send(&ServerMessage::Output { stream: which, chunk })
            }
            RunEvent::InputReady => conn.send(&ServerMessage::InputReady),
            RunEvent::Input(request) => {
                conn.broadcast(TapDirection::Inbound, &request);
                Ok(())
            }
        };
        if let Err(error) = result {
            failed = Some(error);
            break;
        }
    }
    let _ = reader_out.join();
    let _ = reader_err.join();
    if let Ok(requests) = input.join() {
        conn.requests = requests;
    }
    let code = code_rx.recv().unwrap_or(CRASH_EXIT);
    failed.map_or(Ok(code), Err)
}

enum RunEvent {
    Output(OutputStream, Vec<u8>),
    InputReady,
    Input(Request),
}

/// Reads `reader` to EOF, forwarding chunks tagged with `which`.
fn spawn_reader<R: Read + Send + 'static>(
    mut reader: R,
    which: OutputStream,
    tx: SyncSender<RunEvent>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(RunEvent::Output(which, buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
            }
        }
    })
}

/// The supervised-run wall-clock limit (`FAI_RUN_TIMEOUT_MS`, default 300s).
fn run_timeout() -> Duration {
    let ms = std::env::var("FAI_RUN_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_RUN_TIMEOUT_MS);
    Duration::from_millis(ms)
}

/// Serializes a run bundle to a unique temp file (JSON), returning its path.
#[cfg(feature = "rust-reference")]
fn write_bundle(bundle: &WireBundle) -> Result<tempfile::TempPath, String> {
    let mut file = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    serde_json::to_writer(&mut file, bundle).map_err(|e| format!("writing run bundle: {e}"))?;
    Ok(file.into_temp_path())
}
