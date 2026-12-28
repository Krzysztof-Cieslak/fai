//! A TCP reader with no live coroutine frames between independent inputs.
//! A handler can suspend normally. Once it has returned, a task can wait
//! for the next read or a buffered reply with only its saved values.

#[cfg(target_os = "linux")]
use super::small_writes::Reply;
use super::{NetObject, fai_net_close, net_of};
use crate::{
    FAI_UNIT, Value, fai_apply_one, fai_apply_one_borrowed, fai_drop, fai_dup, fai_mark_shared,
    from_bool, scheduler,
};
use std::io;
use std::task::Poll;

/// Check the exact native methods used by the driver. Wrapping even one
/// of these operations retains the ordinary capability dispatch.
#[unsafe(no_mangle)]
pub extern "C" fn fai_net_driver_available(
    recv: Value,
    default_recv: Value,
    close: Value,
    default_close: Value,
    spawn: Value,
    default_spawn: Value,
    send_many: Value,
    default_send_many: Value,
) -> Value {
    let supported = recv == default_recv
        && close == default_close
        && spawn == default_spawn
        && send_many == default_send_many;
    for value in [
        recv,
        default_recv,
        close,
        default_close,
        spawn,
        default_spawn,
        send_many,
        default_send_many,
    ] {
        fai_drop(value);
    }
    from_bool(supported && cfg!(unix))
}

struct Reader {
    conn: Value,
    callback: Value,
    fresh: bool,
    waiting: bool,
    #[cfg(target_os = "linux")]
    pending: Option<Pending>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        debug_assert!(!self.waiting);
        #[cfg(target_os = "linux")]
        debug_assert!(self.pending.is_none());
        fai_net_close(self.conn);
        fai_drop(self.callback);
    }
}

// A short list fits in one bounded nonblocking send. All bytes are
// copied into the worker's packet before the stack can be returned.
#[cfg(target_os = "linux")]
fn with_reply_parts<R>(
    mut chunks: Value,
    f: impl FnOnce(&[io::IoSlice<'_>]) -> Option<R>,
) -> Option<R> {
    let mut segments = [io::IoSlice::new(&[]); 4];
    let mut count = 0;
    while crate::is_boxed(chunks) {
        let slot = segments.get_mut(count)?;
        // SAFETY: the caller owns the entire list throughout the operation.
        let (bytes, tail) = unsafe { super::byte_chunk(chunks) };
        *slot = io::IoSlice::new(bytes);
        chunks = tail;
        count += 1;
    }
    f(&segments[..count])
}

#[cfg(target_os = "linux")]
fn start_reply(socket: &std::sync::Arc<NetObject>, chunks: Value) -> Option<Reply> {
    with_reply_parts(chunks, |parts| super::small_writes::start_reply(socket, parts))
}

#[cfg(target_os = "linux")]
fn complete_reply(socket: &NetObject, chunks: Value, size: usize, result: i32) -> bool {
    let ok = finish_reply(socket, chunks, size, result);
    fai_drop(chunks);
    ok
}

// Only a positive short write needs a starting offset. The submitted
// packet covered one entire list, so the ordinary list cursor can consume
// that prefix first and continue with its existing readiness protocol.
#[cfg(target_os = "linux")]
fn finish_reply(socket: &NetObject, chunks: Value, size: usize, result: i32) -> bool {
    let NetObject::Conn { sock, src } = socket else { return false };
    let mut accepted = match super::small_writes::outcome(result, scheduler::is_cancelled()) {
        Some(Ok(n)) if n == size => return true,
        Some(Ok(0)) | Some(Err(_)) => return false,
        Some(Ok(n)) => Some(n),
        None => None,
    };
    let result = super::send_many_chunks(chunks, |slices| {
        if let Some(n) = accepted.take() {
            return Ok(n);
        }
        super::try_write(sock, src, |stream| super::send_vectored(stream, slices))
    });
    if result.is_ok() {
        scheduler::note_tcp_write(src.token);
    }
    result.is_ok()
}

fn attempt(
    sock: &std::sync::Mutex<mio::net::TcpStream>,
    src: &std::sync::Arc<super::IoSource>,
) -> io::Result<Value> {
    #[cfg(unix)]
    {
        super::receive_short(sock, src, 4096)
    }
    #[cfg(not(unix))]
    {
        use std::io::Read;
        let _ = src;
        let mut buffer = [0; 4096];
        let count = sock.lock().expect("connection lock").read(&mut buffer)?;
        Ok(crate::make_bytes(&buffer[..count]))
    }
}

// WriteThenRead owns a single List Bytes. The projection takes a raw
// field index and acquires an owner before releasing the action.
fn take_chunks(action: Value) -> Value {
    debug_assert_eq!(crate::data_tag_of(action), 2);
    let chunks = crate::fai_data_field(action, 0);
    fai_drop(action);
    chunks
}

// Only a scheduled reply needs a ticket. An idle reader or an ordinary
// queued write keeps the same storage as the original (chunks, length).
#[cfg(target_os = "linux")]
enum Completion {
    Submitted(usize),
    Scheduled(Box<Scheduled>),
}

#[cfg(target_os = "linux")]
struct Scheduled {
    length: usize,
    ticket: super::timer_packets::Ticket,
}

#[cfg(target_os = "linux")]
struct Pending {
    chunks: Value,
    completion: Completion,
}

#[cfg(target_os = "linux")]
impl Drop for Pending {
    fn drop(&mut self) {
        // The queued send owns a separate copy. Keep the original list
        // through any partial-write retry and release it exactly once.
        fai_drop(self.chunks);
    }
}

#[cfg(target_os = "linux")]
fn schedule_reply(socket: &std::sync::Arc<NetObject>, chunks: Value, ms: i64) -> Option<Pending> {
    if ms <= 0 || !super::shared_waits() || scheduler::is_cancelled() {
        return None;
    }
    let data = with_reply_parts(chunks, super::small_writes::copy_packet)?;
    let length = data.len();
    let ticket = super::timer_packets::register(ms, socket, data)?;
    Some(Pending {
        chunks,
        completion: Completion::Scheduled(Box::new(Scheduled { length, ticket })),
    })
}

// WriteAfter transfers its chunks, interval and both methods. The exact
// default method authorizes registering an asynchronous write. A wrapper
// may run arbitrary clock effects and must be invoked on this task.
fn delayed_action(
    reader: &mut Reader,
    socket: &std::sync::Arc<NetObject>,
    action: Value,
) -> Option<Value> {
    let chunks = crate::fai_data_field(action, 0);
    let millis = crate::fai_data_field(action, 1);
    let wait = crate::fai_data_field(action, 2);
    let native = crate::fai_data_field(action, 3);
    fai_drop(action);
    #[cfg(target_os = "linux")]
    if wait == native
        && let Some(pending) = schedule_reply(socket, chunks, crate::unbox_int(millis))
    {
        reader.pending = Some(pending);
        fai_drop(wait);
        fai_drop(native);
        fai_drop(millis);
        return None;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (reader, socket);
    fai_drop(native);
    // SAFETY: the clock method consumes one Int and returns Unit. The
    // transferred closure and its captures stay alive across suspension.
    fai_drop(unsafe { fai_apply_one(wait, millis) });
    Some(chunks)
}

impl Reader {
    fn step(&mut self) -> Poll<()> {
        let socket = net_of(self.conn);
        let NetObject::Conn { sock, src } = &**socket else { return Poll::Ready(()) };
        #[cfg(target_os = "linux")]
        if let Some(pending) = self.pending.as_ref() {
            let size = match &pending.completion {
                Completion::Submitted(size) => *size,
                Completion::Scheduled(operation) => {
                    // Either the reader retracts its registration or the
                    // sender owns it. Only the latter publishes a result.
                    if scheduler::is_cancelled() && operation.ticket.retract() {
                        self.pending = None;
                        return Poll::Ready(());
                    }
                    operation.length
                }
            };
            // A spurious wake cannot authorize sending a second copy.
            let Some(status) = scheduler::send_result() else {
                return Poll::Pending;
            };
            let sent = finish_reply(&socket, pending.chunks, size, status);
            self.pending = None;
            if !sent {
                return Poll::Ready(());
            }
        }
        loop {
            // A voluntary handoff still has a runnable reader. Keep its
            // stack until a real wait, so a wave of suspended callbacks
            // can immediately reuse their stacks on the next request.
            if !self.waiting {
                scheduler::before_tcp_read(src.token);
            }
            let mut direction = src.read.lock().expect("reactor readiness");
            if self.waiting {
                // A cancellation or a spurious wake can leave our original
                // waiter in place. Retract it before the retry or cleanup.
                direction.waiters.remove_current();
                self.waiting = false;
            }
            if scheduler::is_cancelled() {
                return Poll::Ready(());
            }
            let bytes = match attempt(sock, src) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    direction.ready = false;
                    direction.waiters.push(scheduler::current_parked());
                    self.waiting = true;
                    return Poll::Pending;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Poll::Ready(()),
            };
            drop(direction);
            if crate::fai_bytes_length_borrowed(bytes) == crate::imm_int(0) {
                fai_drop(bytes);
                return Poll::Ready(());
            }
            if self.fresh {
                // SAFETY: the initializer takes one owned connection and returns
                // the fully applied, task-private Bytes -> ReadAction callback.
                self.callback = unsafe { fai_apply_one(self.callback, fai_dup(self.conn)) };
                self.fresh = false;
            }
            #[cfg(target_os = "linux")]
            super::small_writes::received(src.token);
            // SAFETY: the reader owns its callback until this step returns,
            // including while suspended. Only the fresh Bytes transfers.
            let action = unsafe { fai_apply_one_borrowed(self.callback, bytes) };
            if action == crate::imm_int(0) {
                return Poll::Ready(());
            }
            if action == crate::imm_int(1) {
                continue;
            }
            let chunks = if crate::data_tag_of(action) == 3 {
                let Some(chunks) = delayed_action(self, &socket, action) else {
                    return Poll::Pending;
                };
                chunks
            } else {
                take_chunks(action)
            };
            #[cfg(target_os = "linux")]
            if !scheduler::is_cancelled()
                && let Some(reply) = start_reply(&socket, chunks)
            {
                match reply {
                    Reply::ReturnStack(size) => {
                        scheduler::begin_send();
                        self.pending =
                            Some(Pending { chunks, completion: Completion::Submitted(size) });
                        return Poll::Pending;
                    }
                    Reply::KeepStack(size) => {
                        let status = scheduler::finish_send();
                        if !complete_reply(&socket, chunks, size, status) {
                            return Poll::Ready(());
                        }
                        continue;
                    }
                }
            }
            let outcome = super::fai_net_send_many(fai_dup(self.conn), chunks);
            let ok = crate::data_tag_of(outcome) == 0;
            fai_drop(outcome);
            if !ok {
                return Poll::Ready(());
            }
        }
    }
}

/// Start one nursery child. The connection and initializer transfer to it
/// before the first invocation, like the captures of an ordinary spawn.
#[unsafe(no_mangle)]
pub extern "C" fn fai_net_start_reader(nursery: Value, conn: Value, init: Value) -> Value {
    let mut reader = Reader {
        conn: fai_mark_shared(conn),
        callback: fai_mark_shared(init),
        fresh: true,
        waiting: false,
        #[cfg(target_os = "linux")]
        pending: None,
    };
    scheduler::spawn_driver(nursery, move || reader.step());
    FAI_UNIT
}

#[cfg(all(test, unix))]
pub(super) mod tests;

#[cfg(all(test, target_os = "linux"))]
mod completions {
    use super::*;
    use crate::reactor::{register, tests::connected_pair};
    use std::io::Read;
    use std::sync::Mutex;

    #[test]
    fn the_buffered_action_transfers_its_only_field() {
        let _guard = crate::tests::lock();
        let before = (crate::live_count(), crate::live_bytes());
        let list = crate::cons_list(&[crate::make_bytes(b"field")]);
        // SAFETY: the single slot transfers the list into WriteThenRead.
        let action = unsafe { crate::fai_make_data(2, 1, &list) };
        let selected = take_chunks(action);
        assert_eq!(selected, list);
        // SAFETY: selected still owns this nonempty List Bytes.
        assert_eq!(unsafe { super::super::byte_chunk(selected) }.0, b"field");
        fai_drop(selected);
        assert_eq!((crate::live_count(), crate::live_bytes()), before);
    }

    #[track_caller]
    fn completion(result: i32, expected: &[u8], success: bool) {
        let _guard = crate::tests::lock();
        let baseline = (crate::live_count(), crate::live_bytes());
        let (mut stream, mut peer) = connected_pair();
        let src = register(&mut stream).unwrap();
        let socket = NetObject::Conn { sock: Mutex::new(stream), src };
        let chunks = crate::cons_list(&[
            crate::make_bytes(b"abc"),
            crate::make_bytes(b""),
            crate::make_bytes(b"de"),
            crate::make_bytes(b"fg"),
        ]);
        assert_eq!(finish_reply(&socket, chunks, 7, result), success);
        fai_drop(chunks);
        drop(socket);
        let mut buf = Vec::new();
        peer.read_to_end(&mut buf).unwrap();
        assert_eq!(buf, expected);
        assert_eq!((crate::live_count(), crate::live_bytes()), baseline);
    }

    #[test]
    fn a_complete_packet_sends_nothing_twice() {
        completion(7, b"", true);
    }

    #[test]
    fn a_short_packet_resumes_in_the_first_piece() {
        completion(1, b"bcdefg", true);
    }

    #[test]
    fn a_partial_packet_can_end_on_an_empty_piece() {
        completion(3, b"defg", true);
    }

    #[test]
    fn a_short_packet_resumes_in_the_last_piece() {
        completion(6, b"g", true);
    }

    #[test]
    fn a_refused_probe_keeps_the_complete_message() {
        completion(-libc::EPERM, b"abcdefg", true);
    }

    #[test]
    fn a_closed_socket_does_not_retry() {
        completion(-libc::EPIPE, b"", false);
    }

    #[test]
    fn a_zero_send_closes_the_request_loop() {
        completion(0, b"", false);
    }
}
