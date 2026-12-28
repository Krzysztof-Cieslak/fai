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
// A completed reader can release its stack while the packet is pending.
// Ordinary sends keep their suspended frames, so keep their smaller limit.
pub(super) const SEND_LIMIT: usize = 512;
const LIMIT: usize = 2 * 1024;
const STORAGE: usize = BATCH * SEND_LIMIT;
const _: () = assert!(LIMIT <= STORAGE);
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
    data: Box<[u8]>,
    used: usize,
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
            data: vec![0; STORAGE].into_boxed_slice(),
            used: 0,
            pending: Vec::with_capacity(BATCH),
        })
    }

    fn push(&mut self, socket: &Arc<NetObject>, bytes: &[io::IoSlice<'_>], length: usize) -> bool {
        // The worker cannot start the next send until the previous sender
        // has parked. Finish that group before reusing any of its bytes.
        if !room(self.pending.len(), self.used, length) && !self.flush() {
            return false;
        }
        let end = self.used + length;
        gather(&mut self.data[self.used..end], bytes);
        self.used = end;
        self.pending.push(Request {
            task: scheduler::current_parked(),
            socket: Arc::clone(socket),
            length,
            completion: RETRY,
        });
        true
    }

    fn flush(&mut self) -> bool {
        self.flush_group(false)
    }

    fn flush_group(&mut self, scheduled: bool) -> bool {
        let available = self.drain();
        self.used = 0;
        if scheduled {
            scheduler::completed::after_send(self.pending.drain(..).map(|request| {
                let written = request.completion == request.length as i32;
                (request.task.complete_send(request.completion), written)
            }));
        } else {
            scheduler::unpark_many(
                self.pending
                    .drain(..)
                    .map(|request| request.task.complete_send(request.completion)),
            );
        }
        available
    }

    fn drain(&mut self) -> bool {
        {
            let mut sq = self.ring.submission();
            let mut offset = 0;
            for (i, request) in self.pending.iter().enumerate() {
                let NetObject::Conn { sock, .. } = &*request.socket else { return false };
                let fd = sock.lock().expect("connection lock").as_raw_fd();
                let end = offset + request.length;
                let packet = &self.data[offset..end];
                offset = end;
                let entry = opcode::Send::new(types::Fd(fd), packet.as_ptr(), packet.len() as u32)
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
            debug_assert_eq!(offset, self.used);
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

// Both limits apply independently. A short packet can use the last byte
// in a group, and a large message never splits across groups.
fn room(count: usize, used: usize, length: usize) -> bool {
    count < BATCH && length <= STORAGE - used
}

// Check the whole write before opening a ring or copying a short header.
fn packet_size(bytes: &[io::IoSlice<'_>], limit: usize) -> Option<usize> {
    debug_assert!(limit <= LIMIT);
    if bytes.len() > MAX_CHUNKS {
        return None;
    }
    let mut length = 0;
    for chunk in bytes {
        if chunk.len() > limit - length {
            return None;
        }
        length += chunk.len();
    }
    (length != 0).then_some(length)
}

fn gather(buffer: &mut [u8], bytes: &[io::IoSlice<'_>]) {
    debug_assert_eq!(packet_size(bytes, LIMIT), Some(buffer.len()));
    let mut length = 0;
    for chunk in bytes {
        buffer[length..length + chunk.len()].copy_from_slice(chunk);
        length += chunk.len();
    }
    debug_assert_eq!(length, buffer.len());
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
// of the usual handoff before the next receive. Never carry this hint
// across a task switch, even when the same worker resumes the task.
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
fn queue(socket: &Arc<NetObject>, bytes: &[io::IoSlice<'_>], length: usize) -> Option<()> {
    STATE.with_borrow_mut(|slot| {
        if matches!(slot, State::Cold) {
            *slot = Queue::new().map_or(State::Disabled, |worker| State::Open(Box::new(worker)));
        }
        let State::Open(worker) = slot else { return None };
        if worker.push(socket, bytes, length) {
            Some(())
        } else {
            *slot = State::Disabled;
            None
        }
    })
}

pub(crate) fn flush() -> bool {
    STATE.with_borrow_mut(|slot| {
        let State::Open(worker) = slot else { return false };
        if worker.pending.is_empty() {
            return false;
        }
        if !worker.flush() {
            *slot = State::Disabled;
        }
        true
    })
}

fn submit(socket: &Arc<NetObject>, bytes: &[io::IoSlice<'_>], length: usize) -> Option<()> {
    if !scheduler::more_runnable() || !scheduler::in_task() {
        return None;
    }
    queue(socket, bytes, length)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Reply {
    ReturnStack(usize),
    KeepStack(usize),
}

// A reader supplies a complete response explicitly, even if its handler
// suspended. Keep a resumed stack across a short send: dropping a wave of
// such stacks would force the next wave of handlers to allocate them again.
fn plan_reply(token: usize, bytes: &[io::IoSlice<'_>]) -> Option<Reply> {
    if reply(token) {
        packet_size(bytes, LIMIT).map(Reply::ReturnStack)
    } else {
        packet_size(bytes, SEND_LIMIT).map(Reply::KeepStack)
    }
}

pub(super) fn start_reply(socket: &Arc<NetObject>, bytes: &[io::IoSlice<'_>]) -> Option<Reply> {
    let NetObject::Conn { src, .. } = &**socket else { return None };
    let plan = plan_reply(src.token, bytes)?;
    let (Reply::ReturnStack(size) | Reply::KeepStack(size)) = plan;
    submit(socket, bytes, size)?;
    Some(plan)
}

pub(super) fn send(
    socket: &Arc<NetObject>,
    bytes: &[io::IoSlice<'_>],
) -> Option<io::Result<usize>> {
    let NetObject::Conn { src, .. } = &**socket else { return None };
    if !reply(src.token) {
        return None;
    }
    submit(socket, bytes, packet_size(bytes, SEND_LIMIT)?)?;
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

// Only plain bytes cross the deadline queue. The reader retains its
// original chunks through completion, including after a short write.
pub(super) fn copy_packet(parts: &[io::IoSlice<'_>]) -> Option<Box<[u8]>> {
    let n = packet_size(parts, SEND_LIMIT)?;
    let mut bytes = vec![0; n].into_boxed_slice();
    gather(&mut bytes, parts);
    Some(bytes)
}

// Called between task turns on a scheduler worker. Every packet has
// left its timer queue and retains its own completion destination.
pub(super) fn send_due(jobs: Vec<super::timer_packets::Packet>) {
    STATE.with_borrow_mut(|slot| {
        if matches!(slot, State::Cold) {
            *slot = Queue::new().map_or(State::Disabled, |q| State::Open(Box::new(q)));
        }
        let mut retry = Vec::new();
        if let State::Open(q) = slot
            && !q.pending.is_empty()
            && !q.flush()
        {
            *slot = State::Disabled;
        }
        for job in jobs {
            if job.task.cancelled_for_write() {
                retry.push(job.task.complete_send(-libc::ECANCELED));
                continue;
            }
            let State::Open(q) = slot else {
                retry.push(job.task.complete_send(RETRY));
                continue;
            };
            let n = job.data.len();
            assert!(room(q.pending.len(), q.used, n));
            let end = q.used + n;
            q.data[q.used..end].copy_from_slice(&job.data);
            q.used = end;
            q.pending.push(Request {
                task: job.task,
                socket: job.socket,
                length: n,
                completion: RETRY,
            });
        }
        if let State::Open(q) = slot
            && !q.pending.is_empty()
            && !q.flush_group(true)
        {
            *slot = State::Disabled;
        }
        scheduler::unpark_many(retry.into_iter());
    });
}

#[cfg(test)]
pub(super) mod tests;
