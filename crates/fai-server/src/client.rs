//! The thin client: connect to (or spawn) the workspace daemon, perform the
//! handshake, and exchange framed requests.
//!
//! [`connect_or_spawn`] returns a ready [`Client`] (handshake done). A daemon
//! whose version doesn't match is told to exit and a fresh one is spawned
//! (version-stamped socket paths already keep different compiler versions apart,
//! so this is a defensive backstop).

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use camino::Utf8Path;
use fai_driver::{CommandSpec, DirtyFile, OutputFormat, RenderOpts, Rendered, TestDisplay};
use interprocess::TryClone;
use interprocess::local_socket::Stream;

use crate::protocol::{
    CommandRequest, InitParams, OutputStream, PROTOCOL_VERSION, Request, Response, RunRequest,
    ServerMessage, StatusInfo, TestRequest, frame_to_json, read_frame, render_tap, write_frame,
};
use crate::transport;

/// The compiler version, sent in the handshake.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// How long to wait for a freshly spawned daemon to accept connections.
const SPAWN_TIMEOUT: Duration = Duration::from_secs(5);

/// How long to wait for a stopped daemon's endpoint to stop answering.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// A client-side failure talking to the daemon.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    /// An I/O error on the connection or while spawning.
    #[error("daemon i/o error: {0}")]
    Io(#[from] io::Error),
    /// The daemon returned an error or an unexpected message.
    #[error("daemon protocol error: {0}")]
    Protocol(String),
    /// A freshly spawned daemon did not accept connections in time.
    #[error("daemon did not start within the timeout")]
    SpawnTimeout,
    /// The `fai` executable could not be located for spawning.
    #[error("cannot locate the fai executable: {0}")]
    NoExecutable(io::Error),
    /// The request may already have caused effects and must not be replayed.
    #[error("daemon request failed after submission: {0}")]
    Submitted(#[source] Box<DaemonError>),
}

impl DaemonError {
    /// Whether execution may have begun before the transport failed.
    #[must_use]
    pub fn may_have_executed(&self) -> bool {
        matches!(self, Self::Submitted(_))
    }

    fn submitted(self) -> Self {
        Self::Submitted(Box::new(self))
    }
}

/// A connected, handshaken client.
pub struct Client {
    stream: Stream,
    log: Option<File>,
}

impl Client {
    fn new(stream: Stream, log_path: Option<&PathBuf>) -> Self {
        let log = log_path.and_then(|p| File::options().create(true).append(true).open(p).ok());
        Self { stream, log }
    }

    fn log(&mut self, direction: &str, json: &str) {
        if let Some(file) = self.log.as_mut() {
            let _ = writeln!(file, "{direction} {json}");
        }
    }

    fn send(&mut self, request: &Request) -> io::Result<()> {
        self.log("->", &frame_to_json(request));
        write_frame(&mut self.stream, request)
    }

    fn next_message(&mut self) -> io::Result<ServerMessage> {
        let message: ServerMessage = read_frame(&mut self.stream)?;
        self.log("<-", &frame_to_json(&message));
        Ok(message)
    }

    /// Sends a request and returns the terminal response, draining any streamed
    /// `Output` frames (none for non-`run` requests).
    fn request(&mut self, request: &Request) -> io::Result<Response> {
        self.send(request)?;
        loop {
            match self.next_message()? {
                ServerMessage::InputReady
                | ServerMessage::Output { .. }
                | ServerMessage::TestEvent(_)
                | ServerMessage::JunitReport(_)
                | ServerMessage::TapFrame(_) => {}
                ServerMessage::Result(response) => return Ok(response),
            }
        }
    }

    /// Runs a command and returns the daemon's rendered output.
    pub fn command(
        &mut self,
        spec: CommandSpec,
        opts: RenderOpts,
        dirty: Vec<DirtyFile>,
    ) -> Result<Rendered, DaemonError> {
        self.command_in_context(spec, opts, dirty, fai_driver::ProjectOptions::default())
    }

    /// Runs a command against a selected shared or personal context.
    pub fn command_in_context(
        &mut self,
        spec: CommandSpec,
        opts: RenderOpts,
        dirty: Vec<DirtyFile>,
        project: fai_driver::ProjectOptions,
    ) -> Result<Rendered, DaemonError> {
        let mutating =
            matches!(&spec, CommandSpec::Build { .. } | CommandSpec::Fmt { check: false, .. });
        let result = (|| match self.request(&Request::Command(CommandRequest {
            spec,
            opts,
            dirty,
            project,
        }))? {
            Response::Command(rendered) => Ok(rendered),
            Response::Error(message) => Err(DaemonError::Protocol(message)),
            other => Err(DaemonError::Protocol(format!("unexpected response: {other:?}"))),
        })();
        if mutating { result.map_err(DaemonError::submitted) } else { result }
    }

    /// Runs a program under daemon supervision, streaming the worker's output to
    /// `out`/`err`, and returns its exit code.
    pub fn stream_run(
        &mut self,
        path: &str,
        args: &[String],
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<i32, DaemonError> {
        self.stream_run_in_context(path, args, out, err, fai_driver::ProjectOptions::default())
    }

    /// Runs a program in a selected project context.
    pub fn stream_run_in_context(
        &mut self,
        path: &str,
        args: &[String],
        out: &mut dyn Write,
        err: &mut dyn Write,
        project: fai_driver::ProjectOptions,
    ) -> Result<i32, DaemonError> {
        self.stream_run_submitted(path, args, out, err, project).map_err(DaemonError::submitted)
    }

    fn stream_run_submitted(
        &mut self,
        path: &str,
        args: &[String],
        out: &mut dyn Write,
        err: &mut dyn Write,
        project: fai_driver::ProjectOptions,
    ) -> Result<i32, DaemonError> {
        self.send(&Request::Run(RunRequest {
            project,
            path: path.to_owned(),
            args: args.to_vec(),
            dirty: Vec::new(),
        }))?;
        let mut reader = self.stream.try_clone()?;
        let (tx, rx) = mpsc::sync_channel(8);
        let receive_tx = tx.clone();
        std::thread::spawn(move || {
            loop {
                let message: io::Result<ServerMessage> = read_frame(&mut reader);
                let ended = matches!(&message, Ok(ServerMessage::Result(_)) | Err(_));
                if receive_tx.send(RunEvent::Server(message)).is_err() || ended {
                    break;
                }
            }
        });
        let (credit, credits) = mpsc::sync_channel(1);
        let finished = Arc::new(AtomicBool::new(false));
        let stopped = finished.clone();
        // This reader owns no daemon socket. A terminal result can therefore
        // close the connection even while the CLI's stdin is still waiting.
        std::thread::spawn(move || {
            let mut input = io::stdin();
            let mut buffer = [0u8; crate::protocol::INPUT_CHUNK_SIZE];
            while credits.recv().is_ok() && !stopped.load(Ordering::Acquire) {
                let read = loop {
                    match input.read(&mut buffer) {
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        result => break result,
                    }
                };
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                let ended = matches!(&read, Ok(0) | Err(_));
                if tx.send(RunEvent::Input(read.map(|n| buffer[..n].to_vec()))).is_err() || ended {
                    break;
                }
            }
        });
        let result = (|| loop {
            let event = rx.recv().map_err(|_| {
                io::Error::new(io::ErrorKind::UnexpectedEof, "run connection ended")
            })?;
            let message = match event {
                RunEvent::Input(bytes) => {
                    let bytes = bytes?;
                    self.send(&if bytes.is_empty() {
                        Request::InputEof
                    } else {
                        Request::Input(bytes)
                    })?;
                    continue;
                }
                RunEvent::Server(message) => message?,
            };
            self.log("<-", &frame_to_json(&message));
            match message {
                ServerMessage::InputReady => {
                    credit
                        .try_send(())
                        .map_err(|_| DaemonError::Protocol("unexpected stdin credit".into()))?;
                }
                ServerMessage::Output { stream: OutputStream::Stdout, chunk } => {
                    out.write_all(&chunk)?;
                    out.flush()?;
                }
                ServerMessage::Output { stream: OutputStream::Stderr, chunk } => {
                    err.write_all(&chunk)?;
                    err.flush()?;
                }
                // `run` produces no test events or tap frames; ignore defensively.
                ServerMessage::TestEvent(_)
                | ServerMessage::JunitReport(_)
                | ServerMessage::TapFrame(_) => {}
                ServerMessage::Result(Response::RunExit(code)) => return Ok(code),
                ServerMessage::Result(Response::Error(message)) => {
                    return Err(DaemonError::Protocol(message));
                }
                ServerMessage::Result(other) => {
                    return Err(DaemonError::Protocol(format!("unexpected response: {other:?}")));
                }
            }
        })();
        finished.store(true, Ordering::Release);
        if result.is_err() {
            let _ = self.send(&Request::Exit);
        }
        result
    }

    /// Runs `example`/`forall` contracts under daemon supervision, printing live
    /// per-contract lines (human mode) as they stream in, then the daemon's
    /// rendered report, and returns its exit code.
    pub fn stream_test(
        &mut self,
        request: TestRequest,
        out: &mut dyn Write,
        err: &mut dyn Write,
        junit: Option<&mut Option<String>>,
    ) -> Result<i32, DaemonError> {
        self.stream_test_submitted(request, out, err, junit).map_err(DaemonError::submitted)
    }

    fn stream_test_submitted(
        &mut self,
        request: TestRequest,
        out: &mut dyn Write,
        err: &mut dyn Write,
        mut junit: Option<&mut Option<String>>,
    ) -> Result<i32, DaemonError> {
        let human = matches!(request.opts.format, OutputFormat::Human);
        let color = request.opts.color;
        let mut display = TestDisplay::default();
        self.send(&Request::Test(request))?;
        loop {
            match self.next_message()? {
                ServerMessage::JunitReport(xml) => {
                    if let Some(report) = &mut junit {
                        **report = Some(xml);
                    }
                }
                ServerMessage::TestEvent(event) => {
                    if human {
                        out.write_all(display.line(&event, color)?.as_bytes())?;
                        out.flush()?;
                    }
                }
                // Selection headers and package notices precede contract events.
                ServerMessage::Output { stream: OutputStream::Stdout, chunk } => {
                    out.write_all(&chunk)?;
                    out.flush()?;
                }
                ServerMessage::Output { stream: OutputStream::Stderr, chunk } => {
                    err.write_all(&chunk)?;
                    err.flush()?;
                }
                ServerMessage::InputReady | ServerMessage::TapFrame(_) => {}
                ServerMessage::Result(Response::Test(rendered)) => {
                    display.finish()?;
                    out.write_all(rendered.stdout.as_bytes())?;
                    err.write_all(rendered.stderr.as_bytes())?;
                    return Ok(rendered.exit);
                }
                ServerMessage::Result(Response::Error(message)) => {
                    return Err(DaemonError::Protocol(message));
                }
                ServerMessage::Result(other) => {
                    return Err(DaemonError::Protocol(format!("unexpected response: {other:?}")));
                }
            }
        }
    }

    /// Subscribes to the daemon's traffic and prints a JSON decode of every
    /// frame on other connections to `out`, one per line, until the connection
    /// closes. A readiness notice is written to `status` once the daemon has
    /// acknowledged the subscription (so a caller can know observation is live).
    ///
    /// Returns `Ok(())` on a clean end of stream (the daemon shut down or the
    /// connection was closed), so an interrupted tap is not reported as an error.
    pub fn tap(&mut self, out: &mut dyn Write, status: &mut dyn Write) -> Result<(), DaemonError> {
        self.send(&Request::Tap)?;
        // The first frame is the subscription acknowledgement; once it arrives,
        // the daemon has registered this tap and every later frame is observed.
        match self.next_message()? {
            ServerMessage::Result(Response::Ok) => {}
            ServerMessage::Result(Response::Error(message)) => {
                return Err(DaemonError::Protocol(message));
            }
            other => {
                return Err(DaemonError::Protocol(format!("unexpected tap response: {other:?}")));
            }
        }
        let _ = writeln!(status, "tapping daemon traffic for this workspace (Ctrl-C to stop)");
        let _ = status.flush();

        loop {
            match self.next_message() {
                Ok(ServerMessage::TapFrame(frame)) => {
                    let _ = writeln!(out, "{}", render_tap(&frame));
                    let _ = out.flush();
                }
                // No other server message is expected on a tap connection; ignore.
                Ok(_) => {}
                // A clean close (the daemon shut down, or we were interrupted) ends
                // the tap without an error.
                Err(error) if is_disconnect(&error) => return Ok(()),
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Queries the daemon's status.
    pub fn status(&mut self) -> Result<StatusInfo, DaemonError> {
        match self.request(&Request::Status)? {
            Response::Status(info) => Ok(info),
            other => Err(DaemonError::Protocol(format!("unexpected response: {other:?}"))),
        }
    }

    /// Asks the daemon to shut down.
    pub fn shutdown(&mut self) -> Result<(), DaemonError> {
        match self.request(&Request::Shutdown)? {
            Response::Ok => Ok(()),
            other => Err(DaemonError::Protocol(format!("unexpected response: {other:?}"))),
        }
    }

    fn handshake(&mut self, root: &Utf8Path) -> io::Result<HandshakeOutcome> {
        let params = InitParams {
            protocol_version: PROTOCOL_VERSION,
            compiler_version: VERSION.to_owned(),
            compiler_build_id: fai_driver::running_tool_id().to_owned(),
            workspace_root: root.as_str().to_owned(),
        };
        match self.request(&Request::Initialize(params))? {
            Response::Initialized(result)
                if crate::protocol::compatible(
                    result.protocol_version,
                    &result.compiler_version,
                    &result.compiler_build_id,
                ) =>
            {
                Ok(HandshakeOutcome::Ready)
            }
            _ => Ok(HandshakeOutcome::Mismatch),
        }
    }
}

enum RunEvent {
    Server(io::Result<ServerMessage>),
    Input(io::Result<Vec<u8>>),
}

/// The result of a handshake attempt.
enum HandshakeOutcome {
    /// Versions match; the client is usable.
    Ready,
    /// The daemon is stale/mismatched and should be replaced.
    Mismatch,
}

/// Connects to the workspace daemon, spawning and waiting for one if needed.
pub fn connect_or_spawn(root: &Utf8Path, log: Option<PathBuf>) -> Result<Client, DaemonError> {
    if let Some(client) = try_handshake(root, log.as_ref())? {
        return Ok(client);
    }

    spawn_daemon(root)?;
    let deadline = Instant::now() + SPAWN_TIMEOUT;
    loop {
        if let Some(client) = try_handshake(root, log.as_ref())? {
            return Ok(client);
        }
        if Instant::now() >= deadline {
            return Err(DaemonError::SpawnTimeout);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Connects to an existing daemon (no spawn). `Ok(None)` if none is running.
pub fn try_connect(root: &Utf8Path, log: Option<PathBuf>) -> Result<Option<Client>, DaemonError> {
    try_handshake(root, log.as_ref())
}

/// Blocks until no daemon answers at `root`'s endpoint — the just-stopped daemon
/// has unlinked its socket and exited — so a following spawn binds a genuinely
/// fresh daemon.
///
/// A daemon acknowledges [`Request::Shutdown`] *before* it unlinks its socket and
/// exits, so a bare `shutdown` returns while the old process is still listening;
/// probing here makes the stop synchronous. Best-effort: returns after
/// [`SHUTDOWN_TIMEOUT`] even if something still answers.
pub fn wait_until_unreachable(root: &Utf8Path) {
    let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
    while transport::connect(root).is_ok() {
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Attempts one connect + handshake. `Ok(None)` means no usable daemon is
/// reachable (none running, or a stale one we just told to exit).
fn try_handshake(root: &Utf8Path, log: Option<&PathBuf>) -> Result<Option<Client>, DaemonError> {
    let Ok(stream) = transport::connect(root) else {
        return Ok(None);
    };
    let mut client = Client::new(stream, log);
    match client.handshake(root) {
        Ok(HandshakeOutcome::Ready) => Ok(Some(client)),
        Ok(HandshakeOutcome::Mismatch) => {
            // Tell the stale daemon to exit; the caller will spawn a fresh one.
            let _ = client.request(&Request::Exit);
            Ok(None)
        }
        // A daemon that died mid-handshake is simply not usable.
        Err(_) => Ok(None),
    }
}

/// Whether an I/O error means the peer closed the connection cleanly (the daemon
/// shut down, or the stream reached EOF), as opposed to a real protocol failure.
fn is_disconnect(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
    )
}

/// Spawns a detached daemon for `root` (same binary, hidden subcommand).
fn spawn_daemon(root: &Utf8Path) -> Result<(), DaemonError> {
    let exe = std::env::current_exe().map_err(DaemonError::NoExecutable)?;
    let mut command = Command::new(exe);
    command
        .arg("__daemon-serve")
        .arg("--project")
        .arg(root.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach(&mut command);
    // On Windows, stop the daemon from inheriting (and holding open) the client's
    // own stdio handles. The daemon's own stdio is set to NUL above, but a plain
    // `CreateProcess` inherits *every* inheritable handle in the client — including
    // its stdout/stderr pipe write ends when the client's output is captured — so
    // the daemon would keep those pipes open for its whole life and a piped client
    // would block until the daemon's idle timeout instead of returning promptly.
    #[cfg(windows)]
    fai_toolchain::prevent_stdio_inheritance();
    command.spawn()?;
    Ok(())
}

/// Applies platform flags to fully detach the spawned daemon.
fn detach(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(not(windows))]
    {
        // On Unix the daemon calls setsid() itself at startup.
        let _ = command;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lost_response(operation: impl FnOnce(&mut Client) -> DaemonError) -> DaemonError {
        use interprocess::local_socket::traits::Listener as _;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = camino::Utf8PathBuf::from(format!(
            "/fai-client-response-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let listener = transport::bind(&root).unwrap();
        let peer = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap();
            let _: Request = read_frame(&mut stream).unwrap();
        });
        let mut client = Client::new(transport::connect(&root).unwrap(), None);
        let error = operation(&mut client);
        peer.join().unwrap();
        if let Some(path) = transport::socket_path(&root) {
            let _ = std::fs::remove_file(path);
        }
        error
    }

    #[test]
    fn lost_run_response_is_not_replayable() {
        let error = lost_response(|client| {
            client.stream_run("Main.fai", &[], &mut Vec::new(), &mut Vec::new()).unwrap_err()
        });
        assert!(error.may_have_executed());
    }

    #[test]
    fn lost_test_response_is_not_replayable_before_the_first_event() {
        let error = lost_response(|client| {
            let request = TestRequest {
                path: None,
                r#match: None,
                seed: None,
                count: None,
                max_size: None,
                list: false,
                deny_focused: false,
                opts: RenderOpts { format: OutputFormat::Json, color: false },
                dirty: vec![],
                project: fai_driver::ProjectOptions::default(),
                junit: false,
            };
            client.stream_test(request, &mut Vec::new(), &mut Vec::new(), None).unwrap_err()
        });
        assert!(error.may_have_executed());
    }

    #[test]
    fn lost_format_write_response_is_not_replayable() {
        let error = lost_response(|client| {
            client
                .command(
                    CommandSpec::Fmt { path: None, check: false },
                    RenderOpts { format: OutputFormat::Human, color: false },
                    vec![],
                )
                .unwrap_err()
        });
        assert!(error.may_have_executed());
    }

    #[test]
    fn lost_build_response_is_not_replayable() {
        let error = lost_response(|client| {
            client
                .command(
                    CommandSpec::Build {
                        path: "Main.fai".into(),
                        out: "program".into(),
                        release: false,
                    },
                    RenderOpts { format: OutputFormat::Human, color: false },
                    vec![],
                )
                .unwrap_err()
        });
        assert!(error.may_have_executed());
    }

    #[test]
    fn lost_read_only_response_can_use_the_fallback() {
        let error = lost_response(|client| {
            client
                .command(
                    CommandSpec::Check { path: None, examples: false },
                    RenderOpts { format: OutputFormat::Human, color: false },
                    vec![],
                )
                .unwrap_err()
        });
        assert!(!error.may_have_executed());
    }

    /// With no daemon at the endpoint, the probe must return promptly rather than
    /// spin until the timeout — a connect to an unbound endpoint refuses at once.
    #[test]
    fn wait_until_unreachable_returns_when_no_daemon() {
        let root = Utf8Path::new("/nonexistent/fai-wait-no-daemon-probe");
        let started = Instant::now();
        wait_until_unreachable(root);
        assert!(
            started.elapsed() < SHUTDOWN_TIMEOUT,
            "probe should return well before the timeout when nothing is listening"
        );
    }
}
