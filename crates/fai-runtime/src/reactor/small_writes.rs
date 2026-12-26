//! A busy worker can submit several short TCP sends in one kernel entry.
//! Every operation is nonblocking. A would-block result returns to the
//! ordinary locked probe and readiness registration on the calling task.

use std::cell::{Cell, RefCell};
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::Arc;

use io_uring::{IoUring, Probe, opcode, types};

use super::NetObject;
use crate::scheduler::{self, Parked};

pub(crate) const BATCH: usize = 64;
const LIMIT: usize = 512;
const MAX_CHUNKS: usize = 8;
const RETRY: i32 = i32::MIN + 1;

struct Request {
    task: Parked,
    socket: Arc<NetObject>,
    length: usize,
    completion: i32,
}

struct Queue {
    ring: IoUring,
    data: Box<[[u8; LIMIT]]>,
    pending: Vec<Request>,
}

impl Queue {
    fn new() -> io::Result<Self> {
        let ring = IoUring::new(BATCH as u32)?;
        let mut probe = Probe::new();
        ring.submitter().register_probe(&mut probe)?;
        if !probe.is_supported(opcode::Send::CODE) || !ring.params().is_feature_nodrop() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(Self {
            ring,
            data: vec![[0; LIMIT]; BATCH].into_boxed_slice(),
            pending: Vec::with_capacity(BATCH),
        })
    }

    fn push(&mut self, socket: &Arc<NetObject>, bytes: &[io::IoSlice<'_>]) -> Option<()> {
        let buffer = self.data.get_mut(self.pending.len())?;
        let length = gather(buffer, bytes);
        self.pending.push(Request {
            task: scheduler::current_parked(),
            socket: Arc::clone(socket),
            length,
            completion: RETRY,
        });
        Some(())
    }

    fn drain(&mut self) -> bool {
        {
            let mut sq = self.ring.submission();
            for (i, request) in self.pending.iter().enumerate() {
                let NetObject::Conn { sock, .. } = &*request.socket else { return false };
                let fd = sock.lock().expect("connection lock").as_raw_fd();
                let entry =
                    opcode::Send::new(types::Fd(fd), self.data[i].as_ptr(), request.length as u32)
                        .flags(libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT)
                        .build()
                        .user_data(i as u64);
                // SAFETY: no SQ polling or other issuer can submit these
                // entries. The worker holds the socket and the stable bytes
                // until every submitted operation has a completion.
                if unsafe { sq.push(&entry) }.is_err() {
                    return false;
                }
            }
        }
        let ring = &mut self.ring;
        let requests = &mut self.pending;
        let mut supported = true;
        let complete = finish(requests.len(), |submit| {
            let skipped = if submit {
                match ring.submit_and_wait(1) {
                    Ok(_) => None,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => None,
                    Err(_) => Some(ring.submission().len()),
                }
            } else {
                wait_readable(ring.as_raw_fd());
                None
            };
            let mut received = 0;
            for entry in ring.completion() {
                requests[entry.user_data() as usize].completion = entry.result();
                supported &= !unavailable(entry.result());
                received += 1;
            }
            (received, skipped)
        });
        complete && supported
    }
}

// On a failed enter, the submission head tells us exactly which suffix
// the kernel has not consumed. Never resubmit it. Keep reaping the prefix
// before releasing any socket or reusing the worker's packet storage.
fn finish(mut pending: usize, mut step: impl FnMut(bool) -> (usize, Option<usize>)) -> bool {
    let mut submit = true;
    while pending > 0 {
        let (received, suffix) = step(submit);
        pending -= received;
        if let Some(skipped) = suffix {
            pending -= skipped;
            submit = false;
        }
    }
    submit
}

// Check the whole write before opening a ring or copying a short header.
fn fits(bytes: &[io::IoSlice<'_>]) -> bool {
    if bytes.len() > MAX_CHUNKS {
        return false;
    }
    let mut length = 0;
    for chunk in bytes {
        if chunk.len() > LIMIT - length {
            return false;
        }
        length += chunk.len();
    }
    length > 0
}

fn gather(buffer: &mut [u8; LIMIT], bytes: &[io::IoSlice<'_>]) -> usize {
    debug_assert!(fits(bytes));
    let mut length = 0;
    for chunk in bytes {
        buffer[length..length + chunk.len()].copy_from_slice(chunk);
        length += chunk.len();
    }
    length
}

// A poll of the private ring can finish reaping outstanding nonblocking
// sends even if a later enter syscall has failed. No more work is submitted.
fn wait_readable(fd: RawFd) {
    let mut fds = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: fds describes a single, live, owned io_uring descriptor.
    unsafe { libc::poll(&mut fds, 1, -1) };
}

enum State {
    Cold,
    Disabled,
    Open(Box<Queue>),
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State::Cold) };
    static RECEIVED: Cell<Option<usize>> = const { Cell::new(None) };
}

// The first send following a read in the same turn can take the place
// of the usual handoff before the next receive. A wake from a timer or
// another operation starts a new turn and keeps its direct write.
#[inline(never)]
pub(super) fn received(token: usize) {
    RECEIVED.set(Some(token));
}

pub(crate) fn reset() {
    RECEIVED.set(None);
}

#[inline(never)]
fn reply(token: usize) -> bool {
    RECEIVED.take() == Some(token)
}

#[inline(never)]
fn queue(socket: &Arc<NetObject>, bytes: &[io::IoSlice<'_>]) -> Option<()> {
    STATE.with_borrow_mut(|slot| {
        if matches!(slot, State::Cold) {
            *slot = Queue::new().map_or(State::Disabled, |worker| State::Open(Box::new(worker)));
        }
        match slot {
            State::Open(worker) => worker.push(socket, bytes),
            _ => None,
        }
    })
}

pub(crate) fn flush() -> bool {
    STATE.with_borrow_mut(|slot| {
        let State::Open(worker) = slot else { return false };
        if worker.pending.is_empty() {
            return false;
        }
        let available = worker.drain();
        let ready =
            worker.pending.drain(..).map(|request| request.task.complete_send(request.completion));
        scheduler::unpark_many(ready);
        if !available {
            *slot = State::Disabled;
        }
        true
    })
}

pub(super) fn start(socket: &Arc<NetObject>, bytes: &[io::IoSlice<'_>]) -> Option<()> {
    let NetObject::Conn { src, .. } = &**socket else { return None };
    if !reply(src.token) || !fits(bytes) || !scheduler::more_runnable() || !scheduler::in_task() {
        return None;
    }
    queue(socket, bytes)
}

pub(super) fn send(
    socket: &Arc<NetObject>,
    bytes: &[io::IoSlice<'_>],
) -> Option<io::Result<usize>> {
    start(socket, bytes)?;
    outcome(scheduler::finish_send(), scheduler::is_cancelled())
}

// A host can permit ring setup yet refuse the send operation. Retire this
// worker's ring after collecting every result, including successful ones.
fn unavailable(n: i32) -> bool {
    matches!(
        n.saturating_neg(),
        libc::EOPNOTSUPP | libc::EINVAL | libc::EPERM | libc::EACCES | libc::ENOSYS
    )
}

pub(super) fn outcome(n: i32, cancelled: bool) -> Option<io::Result<usize>> {
    if n == RETRY || unavailable(n) || matches!(n.saturating_neg(), libc::EAGAIN | libc::EINTR) {
        return if cancelled {
            Some(Err(io::Error::other(scheduler::CANCELLED_MESSAGE)))
        } else {
            None
        };
    }
    Some(if n < 0 { Err(io::Error::from_raw_os_error(-n)) } else { Ok(n as usize) })
}

#[cfg(test)]
pub(super) mod tests;
