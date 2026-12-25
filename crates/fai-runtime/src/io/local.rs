//! Bounded local byte streams. The caller owns framing, endpoint naming and
//! connection policy. Pending reads and end-of-stream have separate results.

use super::system::{finish, location};
use super::*;
use std::io::{self, ErrorKind};
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

#[cfg(windows)]
use interprocess::os::windows::named_pipe::{
    DuplexPipeStream, PipeListener, PipeListenerOptions, pipe_mode::Bytes as ByteMode,
};
#[cfg(windows)]
pub(super) type Port = PipeListener<ByteMode, ByteMode>;
#[cfg(windows)]
pub(super) type Socket = DuplexPipeStream<ByteMode>;
#[cfg(unix)]
pub(super) use std::os::unix::net::{UnixListener as Port, UnixStream as Socket};

#[cfg(unix)]
fn bind(path: &Path) -> io::Result<Port> {
    use std::os::unix::fs::PermissionsExt;
    let listener = Port::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

#[cfg(windows)]
fn pipe_name(path: &Path) -> io::Result<PathBuf> {
    if path.file_name() != Some(path.as_os_str())
        || path.as_os_str().as_encoded_bytes().contains(&0)
    {
        return Err(io::Error::new(ErrorKind::InvalidInput, "expected a local pipe name"));
    }
    Ok(Path::new(r"\\.\pipe").join(path))
}

const WINDOW: usize = 65536;

#[cfg(windows)]
fn bind(path: &Path) -> io::Result<Port> {
    // A PIPE_NOWAIT write larger than the available quota can make zero
    // progress even on an empty pipe. Reserve one complete write in each
    // direction instead of the local-socket wrapper's 512-byte defaults.
    PipeListenerOptions::new()
        .path(pipe_name(path)?)
        .nonblocking(true)
        .input_buffer_size_hint(WINDOW as u32)
        .output_buffer_size_hint(WINDOW as u32)
        .create_duplex::<ByteMode>()
}

#[cfg(unix)]
fn connect(path: &Path) -> io::Result<Socket> {
    let stream = Socket::connect(path)?;
    stream.set_nonblocking(true)?;
    Ok(stream)
}

#[cfg(windows)]
fn connect(path: &Path) -> io::Result<Socket> {
    use interprocess::ConnectWaitMode;
    let wait = ConnectWaitMode::Timeout(Duration::from_millis(250));
    let stream = Socket::connect_by_path_with_wait_mode(pipe_name(path)?, wait)?;
    stream.set_nonblocking(true)?;
    Ok(stream)
}

#[cfg(unix)]
fn accept(listener: &Port) -> io::Result<Socket> {
    let (stream, _) = listener.accept()?;
    stream.set_nonblocking(true)?;
    Ok(stream)
}

#[cfg(windows)]
fn accept(listener: &Port) -> io::Result<Socket> {
    listener.accept()
}

#[cfg(unix)]
fn receive(mut stream: &Socket, buffer: &mut [u8]) -> io::Result<usize> {
    stream.read(buffer)
}

#[cfg(windows)]
fn receive(mut stream: &Socket, buffer: &mut [u8]) -> io::Result<usize> {
    use std::os::windows::io::{AsHandle, AsRawHandle};
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{
        ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED,
    };
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;

    // PIPE_NOWAIT can report ERROR_NO_DATA for an open, empty pipe. The
    // stream reader translates some pipe errors to EOF, so inspect available
    // bytes before reading. A disconnected peer still drains buffered bytes.
    let mut available = 0;
    // SAFETY: the stream retains the pipe handle, `available` is a writable
    // DWORD, and no output buffer or other optional output is requested.
    let ok = unsafe {
        PeekNamedPipe(
            stream.as_handle().as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    };
    if ok == 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA) => Ok(0),
            _ => Err(error),
        };
    }
    if available == 0 {
        return Err(ErrorKind::WouldBlock.into());
    }
    let length = buffer.len().min(available as usize);
    stream.read(&mut buffer[..length])
}

#[cfg(unix)]
fn wait(handle: &impl std::os::fd::AsRawFd, timeout: Duration) -> io::Result<bool> {
    let mut poll = libc::pollfd { fd: handle.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: the live handle owns this descriptor for the entire call. There
    // is exactly one initialized, writable pollfd and the timeout is bounded.
    let ready = unsafe { libc::poll(&mut poll, 1, timeout.as_millis() as i32) };
    if ready < 0 { Err(io::Error::last_os_error()) } else { Ok(ready > 0) }
}

fn try_io<T>(operation: impl FnOnce() -> io::Result<T>) -> Result<Option<T>> {
    match operation() {
        Ok(item) => Ok(Some(item)),
        Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn read_ready<T>(
    timeout: Duration,
    #[cfg(unix)] handle: &impl std::os::fd::AsRawFd,
    mut read: impl FnMut() -> io::Result<T>,
) -> Result<Option<T>> {
    let value = try_io(&mut read)?;
    if value.is_some() || timeout.is_zero() {
        return Ok(value);
    }
    #[cfg(unix)]
    {
        if try_io(|| wait(handle, timeout))? == Some(true) {
            return try_io(read);
        }
    }
    #[cfg(windows)]
    {
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            std::thread::sleep(Duration::from_millis(1));
            if let Some(item) = try_io(&mut read)? {
                return Ok(Some(item));
            }
        }
    }
    Ok(None)
}

fn owned_int(value: Value) -> i64 {
    let n = crate::unbox_int(value);
    crate::fai_drop(value);
    n
}

fn duration(n: i64) -> Result<Duration> {
    if !(0..=1000).contains(&n) {
        return Err(Error::new(Kind::InvalidArgument, "local timeout must be in 0..1000 ms"));
    }
    Ok(Duration::from_millis(n as u64))
}

fn count(n: i64) -> Result<usize> {
    if !(1..=1_048_576).contains(&n) {
        return Err(Error::new(Kind::InvalidArgument, "local read limit must be in 1..1048576"));
    }
    Ok(n as usize)
}

fn socket_value(stream: Socket) -> Value {
    file_handle_value(PathBuf::new(), FileState::Socket(Some(Arc::new(stream))))
}

fn owner(value: Value) -> Arc<FileObject> {
    let handle = file_arc(value);
    crate::fai_drop(value);
    handle
}

fn socket(value: Value) -> Result<Arc<Socket>> {
    let state = owner(value);
    match &*state.state.lock().expect("socket state") {
        FileState::Socket(Some(socket)) => Ok(Arc::clone(socket)),
        _ => Err(closed()),
    }
}

/// Bind one local endpoint. Existing addresses are never overwritten.
#[unsafe(no_mangle)]
pub extern "C" fn fai_local_bind(path: Value) -> Value {
    let result = location(path).and_then(|path| {
        run_io(move |_| match bind(&path) {
            Ok(port) => Ok(Some((path, port))),
            Err(error) if error.kind() == ErrorKind::AddrInUse => Ok(None),
            Err(error) => Err(error.into()),
        })
    });
    finish(result, |item| {
        some(item.map(|(path, listener)| {
            file_handle_value(path, FileState::Port(Some(Arc::new(listener))))
        }))
    })
}

/// Remove a local socket name without following links or removing ordinary files.
#[unsafe(no_mangle)]
pub extern "C" fn fai_local_unlink(path: Value) -> Value {
    let result = location(path).and_then(|path| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt;
            run_io(move |_| {
                if !std::fs::symlink_metadata(&path)?.file_type().is_socket() {
                    return Err(Error::new(Kind::InvalidArgument, "expected a socket file"));
                }
                Ok(std::fs::remove_file(path)?)
            })
        }
        #[cfg(windows)]
        {
            pipe_name(&path)?;
            Ok(())
        }
    });
    finish(result, |_| crate::FAI_UNIT)
}

/// Connect to a local endpoint, leaving the returned stream nonblocking.
#[unsafe(no_mangle)]
pub extern "C" fn fai_local_connect(path: Value) -> Value {
    let result = location(path).and_then(|path| run_io(move |_| Ok(connect(&path)?)));
    finish(result, socket_value)
}

/// Accept at most one connection within the caller's bounded wait.
#[unsafe(no_mangle)]
pub extern "C" fn fai_local_accept(port: Value, timeout: Value) -> Value {
    let state = owner(port);
    let result = duration(owned_int(timeout)).and_then(|wait| {
        let listener = match &*state.state.lock().expect("port state") {
            FileState::Port(Some(listener)) => Arc::clone(listener),
            _ => return Err(closed()),
        };
        run_io(move |_| {
            read_ready(
                wait,
                #[cfg(unix)]
                &*listener,
                || accept(&listener),
            )
        })
    });
    finish(result, |item| some(item.map(socket_value)))
}

fn optional_bytes(item: Option<Vec<u8>>) -> Value {
    some(item.map(|bytes| crate::make_bytes(&bytes)))
}

/// Read at most the requested number of bytes. A pending read returns None.
#[unsafe(no_mangle)]
pub extern "C" fn fai_local_read(value: Value, limit: Value, timeout: Value) -> Value {
    let stream = socket(value);
    let limit = count(owned_int(limit));
    let wait = duration(owned_int(timeout));
    let result = run_io(move |_| {
        let stream = stream?;
        let mut buffer = vec![0; limit?];
        let n = read_ready(
            wait?,
            #[cfg(unix)]
            &*stream,
            || receive(&stream, &mut buffer),
        )?;
        Ok(n.map(|n| {
            buffer.truncate(n);
            buffer
        }))
    });
    finish(result, optional_bytes)
}

/// Make a nonblocking write from a validated offset and report actual progress.
#[unsafe(no_mangle)]
pub extern "C" fn fai_local_write(value: Value, bytes: Value, offset: Value) -> Value {
    let index = usize::try_from(owned_int(offset)).unwrap_or(usize::MAX);
    let result = socket(value).and_then(|stream| {
        // SAFETY: the caller transfers a Bytes owner through this nonblocking probe.
        let data = unsafe { crate::bytes_bytes(bytes) };
        let suffix = data
            .get(index..)
            .ok_or_else(|| Error::new(Kind::InvalidArgument, "invalid local write offset"))?;
        Ok(try_io(|| (&*stream).write(&suffix[..suffix.len().min(WINDOW)]))?.unwrap_or(0))
    });
    crate::fai_drop(bytes);
    finish(result, |n| crate::imm_int(n as i64))
}

/// Expire every alias. An in-flight bounded operation retains its own handle.
#[unsafe(no_mangle)]
pub extern "C" fn fai_local_close(value: Value) -> Value {
    let state = owner(value);
    let _ = close_state(&mut state.state.lock().expect("local handle state"));
    crate::FAI_UNIT
}

// Stdin may be a console, file, or anonymous pipe. Keep at most one read
// outstanding across timeouts. Never start reading before the first request,
// or consume another byte after satisfying the requested window.
struct Input {
    request: mpsc::Sender<usize>,
    response: mpsc::Receiver<io::Result<Vec<u8>>>,
    pending: bool,
    saved: Vec<u8>,
}

impl Input {
    fn start() -> io::Result<Self> {
        let (request, requests) = mpsc::channel::<usize>();
        let (responses, response) = mpsc::channel();
        std::thread::Builder::new().name("fai-stdin".into()).spawn(move || {
            while let Ok(limit) = requests.recv() {
                let mut buffer = vec![0; limit];
                let result = io::stdin().read(&mut buffer).map(|n| {
                    buffer.truncate(n);
                    buffer
                });
                if responses.send(result).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self { request, response, pending: false, saved: Vec::new() })
    }

    fn read(&mut self, limit: usize, timeout: Duration) -> Result<Option<Vec<u8>>> {
        if self.saved.is_empty() {
            if !self.pending {
                self.request.send(limit).map_err(|_| closed())?;
                self.pending = true;
            }
            let received = match self.response.recv_timeout(timeout) {
                Ok(result) => result,
                Err(mpsc::RecvTimeoutError::Timeout) => return Ok(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(closed()),
            };
            self.pending = false;
            self.saved = received?;
        }
        let rest = self.saved.split_off(limit.min(self.saved.len()));
        Ok(Some(std::mem::replace(&mut self.saved, rest)))
    }
}

/// Read a bounded stdin chunk, retaining a pending read through a timeout.
#[unsafe(no_mangle)]
pub extern "C" fn fai_local_input(limit: Value, timeout: Value) -> Value {
    static INPUT: OnceLock<Mutex<Option<Input>>> = OnceLock::new();
    let size = count(owned_int(limit));
    let wait = duration(owned_int(timeout));
    let result = run_io(move |_| {
        let mut input = INPUT
            .get_or_init(Mutex::default)
            .try_lock()
            .map_err(|_| Error::new(Kind::InvalidArgument, "concurrent stdin read"))?;
        if input.is_none() {
            *input = Some(Input::start()?);
        }
        input.as_mut().ok_or_else(closed)?.read(size?, wait?)
    });
    finish(result, optional_bytes)
}

/// Write arbitrary bytes to stdout or stderr and flush before returning.
#[unsafe(no_mangle)]
pub extern "C" fn fai_local_output(stderr: Value, bytes: Value) -> Value {
    let error = owned_int(stderr) != 0;
    // SAFETY: copy the live Bytes payload before dispatching blocking work.
    let data = unsafe { crate::bytes_bytes(bytes) }.to_vec();
    crate::fai_drop(bytes);
    let result = run_io(move |_| {
        fn send(mut out: impl Write, data: &[u8]) -> Result<()> {
            out.write_all(data)?;
            Ok(out.flush()?)
        }
        if error { send(io::stderr().lock(), &data) } else { send(io::stdout().lock(), &data) }
    });
    finish(result, |_| crate::FAI_UNIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_full_nonblocking_window_fits_in_an_empty_local_pipe_in_both_directions() {
        let path = PathBuf::from(format!("fai-window-test-{}", std::process::id()));
        let port = bind(&path).unwrap();
        let mut client = connect(&path).unwrap();
        let mut server = accept(&port).unwrap();
        let input = vec![42; WINDOW];
        let output = vec![123; WINDOW];
        assert_eq!(client.write(&input).unwrap(), WINDOW);
        assert_eq!(server.write(&output).unwrap(), WINDOW);
        let mut buf = vec![0; WINDOW];
        server.read_exact(&mut buf).unwrap();
        assert_eq!(buf, input);
        client.read_exact(&mut buf).unwrap();
        assert_eq!(buf, output);
    }

    #[test]
    fn connected_empty_stream_is_pending_until_the_writer_closes() {
        #[cfg(unix)]
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(unix)]
        let path = directory.path().join("io.sock");
        #[cfg(windows)]
        let path = PathBuf::from(format!("fai-local-test-{}", std::process::id()));
        let port = bind(&path).unwrap();
        assert_eq!(accept(&port).unwrap_err().kind(), ErrorKind::WouldBlock);
        let mut peer = connect(&path).unwrap();
        let mut child = accept(&port).unwrap();
        let mut bytes = [0; 4];
        assert_eq!(receive(&child, &mut bytes).unwrap_err().kind(), ErrorKind::WouldBlock);
        assert_eq!(receive(&peer, &mut bytes).unwrap_err().kind(), ErrorKind::WouldBlock);
        peer.write_all(b"abcd").unwrap();
        assert_eq!(receive(&child, &mut bytes[..2]).unwrap(), 2);
        assert_eq!(&bytes[..2], b"ab");
        child.write_all(b"ok").unwrap();
        assert_eq!(receive(&peer, &mut bytes).unwrap(), 2);
        assert_eq!(&bytes[..2], b"ok");
        drop(peer);
        assert_eq!(receive(&child, &mut bytes).unwrap(), 2);
        assert_eq!(&bytes[..2], b"cd");
        let eof = read_ready(
            Duration::from_secs(1),
            #[cfg(unix)]
            &child,
            || receive(&child, &mut bytes),
        )
        .unwrap();
        assert_eq!(eof, Some(0));
    }

    #[test]
    fn bounded_read_does_not_narrow_full_width_counts() {
        assert!(count(i64::MAX).is_err());
        assert!(count(0).is_err());
        assert_eq!(count(1 << 20).unwrap(), 1 << 20);
    }

    #[test]
    fn timeout_bound_includes_a_nonblocking_probe() {
        assert_eq!(duration(0).unwrap(), Duration::ZERO);
        assert!(duration(-1).is_err());
        assert!(duration(1001).is_err());
    }

    #[test]
    fn pending_input_keeps_one_request_and_preserves_a_shorter_retry() {
        let (request, rx) = mpsc::channel();
        let (tx, response) = mpsc::channel();
        let mut input = Input { request, response, pending: false, saved: Vec::new() };
        assert_eq!(input.read(5, Duration::ZERO).unwrap(), None);
        assert_eq!(rx.try_recv().unwrap(), 5);
        tx.send(Ok(b"hello".to_vec())).unwrap();
        assert_eq!(input.read(2, Duration::ZERO).unwrap().unwrap(), b"he");
        assert_eq!(input.read(10, Duration::ZERO).unwrap().unwrap(), b"llo");
        assert!(rx.try_recv().is_err());
    }
}
