//! Uniform-value ABI for the standard-library process host.

use super::*;
use crate::Value;
use std::mem::ManuallyDrop;

fn field(value: Value, index: i64) -> Value {
    crate::fai_data_peek(value, crate::imm_int(index))
}
fn text(value: Value) -> String {
    // SAFETY: the standard host signature supplies a live String.
    unsafe { crate::string_str(value) }.to_owned()
}
fn list(mut value: Value) -> Vec<Value> {
    let mut result = Vec::new();
    while value & 1 == 0 {
        result.push(field(value, 0));
        value = field(value, 1);
    }
    result
}
fn optional(value: Value) -> Option<Value> {
    (value & 1 == 0).then(|| field(value, 0))
}
fn data(tag: i64, fields: &[Value]) -> Value {
    // SAFETY: every field is an owned uniform value transferred to the cell.
    unsafe { crate::fai_make_data(tag, fields.len() as i64, fields.as_ptr()) }
}
fn option(value: Option<Value>) -> Value {
    value.map_or(crate::imm_int(0), |v| data(1, &[v]))
}
fn string(value: &str) -> Value {
    crate::make_string(value.as_bytes())
}
fn integer(value: i64) -> Value {
    crate::fai_box_int(value)
}
fn errors(value: &Error) -> Value {
    data(
        0,
        &[
            integer(value.code),
            values(value.exits.iter().map(|v| option(v.as_ref().map(exit)))),
            integer(value.kind),
            string(&value.message),
            integer(value.stage),
        ],
    )
}
fn result(value: Result<Value, Error>) -> Value {
    match value {
        Ok(v) => data(0, &[v]),
        Err(e) => data(1, &[errors(&e)]),
    }
}
fn values(items: impl IntoIterator<Item = Value>) -> Value {
    let items: Vec<_> = items.into_iter().collect();
    items.into_iter().rev().fold(crate::imm_int(0), |tail, head| data(1, &[head, tail]))
}
fn exit(value: &Exit) -> Value {
    match value {
        Exit::Code(code) => data(0, &[integer(*code)]),
        Exit::Signal(signal, core) => data(1, &[integer(*signal), integer(i64::from(*core))]),
    }
}
fn session(value: Value) -> Arc<Session> {
    // SAFETY: the opaque host Session is a live process resource cell.
    let raw = unsafe { crate::read_i64(crate::as_obj(value), crate::HANDLE_PTR_OFFSET) };
    // SAFETY: the cell retains this Arc; ManuallyDrop borrows its reference.
    let borrowed = ManuallyDrop::new(unsafe { Arc::from_raw(raw as usize as *const Session) });
    Arc::clone(&borrowed)
}
fn handle(value: Arc<Session>) -> Value {
    let raw = Arc::into_raw(value) as usize as i64;
    let object = crate::alloc_obj(crate::HEADER_SIZE + 8, &raw const crate::FAI_PROCESS_DESC);
    // SAFETY: the new resource cell owns exactly one Arc reference.
    unsafe { crate::write_i64(object, crate::HANDLE_PTR_OFFSET, raw) };
    crate::from_obj(object)
}
pub(crate) fn drop_handle(raw: i64) {
    // SAFETY: the dead cell transfers its unique Arc reference to Drop.
    drop(unsafe { Arc::from_raw(raw as usize as *const Session) });
}
fn duration(value: Value) -> Result<Option<Duration>, Error> {
    optional(value)
        .map(|v| {
            let n = crate::unbox_int(v);
            if n <= 0 {
                Err(error(1, 0, "timeout must be positive"))
            } else {
                Ok(Duration::from_millis(n as u64))
            }
        })
        .transpose()
}
fn options(value: Value) -> Result<Options, Error> {
    let buffer = crate::unbox_int(field(value, 0));
    let chunk = crate::unbox_int(field(value, 1));
    let grace = crate::unbox_int(field(value, 3));
    let poll = crate::unbox_int(field(value, 4));
    if !(1..=1_073_741_824).contains(&buffer)
        || !(1..=buffer).contains(&chunk)
        || grace < 0
        || !(1..=1000).contains(&poll)
    {
        return Err(error(1, 0, "invalid process buffer, chunk, grace or poll limit"));
    }
    Ok(Options {
        buffer: buffer as usize,
        chunk: chunk as usize,
        drain: duration(field(value, 2))?,
        grace: Duration::from_millis(grace as u64),
        poll: Duration::from_millis(poll as u64),
        timeout: duration(field(value, 5))?,
    })
}

fn command(v: Value) -> Spec {
    Spec {
        arguments: list(field(v, 0)).into_iter().map(text).collect(),
        directory: text(field(v, 1)),
        edits: list(field(v, 2))
            .into_iter()
            .map(|e| (text(field(e, 0)), optional(field(e, 1)).map(text)))
            .collect(),
        executable: text(field(v, 3)),
        inherit: crate::unbox_int(field(v, 4)) != 0,
        stderr: crate::unbox_int(field(v, 5)),
        stdin: crate::unbox_int(field(v, 6)),
        stdout: crate::unbox_int(field(v, 7)),
    }
}

#[cfg(windows)]
fn private_stdio() {
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: these constants are the documented standard handle selectors.
        let handle = unsafe { GetStdHandle(id) };
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            // SAFETY: borrow a standard handle and clear only inheritance. Rust's
            // Command duplicates the requested standard streams for the child.
            unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

fn dispatch(raw: Value, detached: bool) -> Value {
    let spec = command(raw);
    crate::fai_drop(raw);
    let mode = if detached { 2 } else { 1 };
    if !spec.validate() || [spec.stdin, spec.stdout, spec.stderr] != [mode; 3] {
        return crate::err_result("invalid process or standard stream mode");
    }
    let answer = spec.command().and_then(|mut child| {
        #[cfg(windows)]
        private_stdio();
        if detached {
            use std::process::Stdio;
            child.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                use windows_sys::Win32::System::Threading::{
                    CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
                };
                child.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                // SAFETY: the closure calls only the async-signal-safe setsid
                // between fork and exec, with no allocation or inherited locks.
                unsafe {
                    child.pre_exec(|| {
                        if libc::setsid() < 0 {
                            Err(std::io::Error::last_os_error())
                        } else {
                            Ok(())
                        }
                    });
                }
            }
            let mut process = child.spawn()?;
            let pid = process.id();
            // A parent which outlives the detached process must still reap it.
            let _ = std::thread::Builder::new().spawn(move || {
                let _ = process.wait();
            });
            Ok(i64::from(pid))
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                Err(child.exec())
            }
            #[cfg(windows)]
            {
                Ok(i64::from(child.status()?.code().unwrap_or(1)))
            }
        }
    });
    match answer {
        Ok(n) => crate::ok_result(integer(n)),
        Err(error) => crate::err_result(&error.to_string()),
    }
}

/// Hand a program the caller's terminal and arguments. Unix replaces the
/// current process; Windows waits for the child and returns its exit code.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_forward(spec: Value) -> Value {
    dispatch(spec, false)
}

/// Start an independent process with disconnected standard streams.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_detach(spec: Value) -> Value {
    dispatch(spec, true)
}

// A foreground program must remain in the terminal's process group. A
// supervised pipeline would receive SIGTTIN or SIGTTOU on terminal access.
pub(super) fn foreground(spec: Spec) -> io::Result<Exit> {
    if !spec.validate() || [spec.stdin, spec.stdout, spec.stderr] != [1; 3] {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected inherited standard streams",
        ));
    }
    #[cfg(windows)]
    private_stdio();
    let status = spec.command()?.status()?;
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        match status.signal() {
            Some(signal) => Ok(Exit::Signal(i64::from(signal), status.core_dumped())),
            None => status
                .code()
                .map(|code| Exit::Code(i64::from(code)))
                .ok_or_else(|| io::Error::other("missing child exit code")),
        }
    }
    #[cfg(windows)]
    {
        status
            .code()
            .map(|code| Exit::Code(i64::from(code as u32)))
            .ok_or_else(|| io::Error::other("missing child exit code"))
    }
}

/// Run one command on the caller's terminal and wait for its native status.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_run_foreground(raw: Value) -> Value {
    let spec = command(raw);
    crate::fai_drop(raw);
    let result = if crate::scheduler::in_task() {
        crate::scheduler::run_blocking(Box::new(move || foreground(spec)))
    } else {
        foreground(spec)
    };
    match result {
        Ok(value) => crate::ok_result(exit(&value)),
        Err(error) => crate::err_result(&error.to_string()),
    }
}

/// Start one command or a connected pipeline in a single supervised scope.
#[unsafe(no_mangle)]
pub extern "C" fn fai_process_start(specs: Value, config: Value) -> Value {
    let commands = list(specs).into_iter().map(command).collect();
    let config_result = options(config);
    crate::fai_drop(specs);
    crate::fai_drop(config);
    result(config_result.and_then(|options| Session::start(commands, options)).map(handle))
}

/// Consume the next bounded output chunk, parking until output or completion.
#[unsafe(no_mangle)]
pub extern "C" fn fai_process_next(value: Value) -> Value {
    let owned = session(value);
    crate::fai_drop(value);
    result(owned.next().map(|v| {
        option(v.map(|v| {
            data(
                0,
                &[
                    crate::make_bytes(&v.bytes),
                    integer(v.stage as i64),
                    integer(i64::from(v.stderr)),
                ],
            )
        }))
    }))
}

/// Write at most the configured chunk size, returning the completed byte count.
#[unsafe(no_mangle)]
pub extern "C" fn fai_process_write(value: Value, bytes: Value) -> Value {
    let owned = session(value);
    crate::fai_drop(value);
    // SAFETY: bytes stays owned across the wait; Fai allocations never move.
    let output = owned.write(unsafe { crate::bytes_bytes(bytes) });
    crate::fai_drop(bytes);
    result(output.map(|n| integer(n as i64)))
}

/// Close stdin after its pending write, idempotently.
#[unsafe(no_mangle)]
pub extern "C" fn fai_process_end_input(value: Value) -> Value {
    let owned = session(value);
    crate::fai_drop(value);
    result(owned.end_input().map(|()| crate::FAI_UNIT))
}

/// Request graceful shutdown without waiting for the supervisor.
#[unsafe(no_mangle)]
pub extern "C" fn fai_process_stop(value: Value) -> Value {
    let owned = session(value);
    crate::fai_drop(value);
    owned.stop();
    crate::FAI_UNIT
}

/// Return observed stage exits, preserving missing statuses during execution.
#[unsafe(no_mangle)]
pub extern "C" fn fai_process_status(value: Value) -> Value {
    let owned = session(value);
    crate::fai_drop(value);
    let state = lock(&owned.shared.state);
    values(state.exits.iter().map(|v| option(v.as_ref().map(exit))))
}

/// Return the open session's original OS process IDs in command order.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_child_ids(value: Value) -> Value {
    let owned = session(value);
    crate::fai_drop(value);
    values(owned.child_ids().into_iter().map(|id| integer(i64::from(id))))
}

/// End the scope, join supervision, and return final exits and all failures.
#[unsafe(no_mangle)]
pub extern "C" fn fai_process_close(value: Value) -> Value {
    let owned = session(value);
    crate::fai_drop(value);
    owned.close();
    let state = lock(&owned.shared.state);
    data(
        0,
        &[
            values(state.cleanup.iter().map(errors)),
            values(state.exits.iter().map(|v| option(v.as_ref().map(exit)))),
            option(state.failure.as_ref().map(errors)),
        ],
    )
}
