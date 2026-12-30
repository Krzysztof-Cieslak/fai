//! The network I/O reactor: readiness-driven non-blocking sockets over [`mio`].
//!
//! On Linux, up to two idle workers can wait on the same selector. Busy
//! workers share a nonblocking poll. Single-worker schedulers use `mio::Poll`
//! directly. Other configurations use a dedicated reactor thread. These
//! paths translate OS readiness events
//! (epoll/kqueue/IOCP) into task wakeups. Worker threads register their own
//! sockets (the `Registry` is `Send + Sync`) and perform the actual read/write
//! syscalls themselves; the reactor only says "this socket is now readable /
//! writable → wake whoever waits on it". This **readiness** model (rather than a
//! completion/callback loop) is the natural fit for the M:N work-stealing
//! scheduler: the worker that owns a task does its I/O. The poll driver
//! exchanges only readiness notifications with the task.
//!
//! A socket operation runs as a retry loop: attempt the syscall; on `WouldBlock`,
//! `try_io` parks the task until the reactor signals
//! readiness, then the loop retries. A per-direction readiness latch closes the
//! lost-wake race — the reactor records readiness even when no task is waiting
//! yet, so a readiness edge that arrives between the failed syscall and the park
//! is observed. The readiness lock spans the syscall and waiter registration, so
//! another operation cannot consume that edge in between them. After a locked
//! `WouldBlock` probe, a previously delivered edge is stale and is discarded before
//! registering the waiter; a new delivery cannot acquire the lock until then.
//!
//! The reactor starts lazily on the first socket registration or timer.
//! An accepted Linux stream can finish without registering with epoll if
//! all its nonblocking probes make progress.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use mio::event::Source;
use mio::{Events, Interest, Poll, Registry, Token, Waker};

use crate::scheduler::{self, Parked};

#[cfg(target_os = "linux")]
pub(crate) mod small_writes;

#[cfg(target_os = "linux")]
pub(crate) mod timer_packets;

mod read_driver;
pub use read_driver::{fai_net_driver_available, fai_net_start_reader};

/// The reserved poll token for the reactor's own [`Waker`], used to break an
/// in-progress `poll` when a newly registered timer's deadline is sooner than the
/// current poll timeout (so it is not missed). Socket tokens start at 1.
const WAKER_TOKEN: Token = Token(0);

/// One direction's (read or write) readiness state for a registered socket.
#[derive(Default)]
struct Readiness {
    /// A readiness edge has arrived since it was last consumed. Set by the reactor,
    /// cleared by a locked WouldBlock probe or a waiter. A wake ahead of the park is observed.
    ready: bool,
    /// Every operation currently waiting for this direction.
    waiters: IoWaiters,
}

/// A direction usually has one reader or writer. Keep the first registration
/// inline and allocate only for additional simultaneous operations.
#[derive(Default)]
struct IoWaiters {
    first: Option<Parked>,
    more: Vec<Parked>,
}

impl IoWaiters {
    fn push(&mut self, task: Parked) {
        if self.first.is_none() && self.more.is_empty() {
            self.first = Some(task);
        } else {
            self.more.push(task);
        }
    }

    fn remove_current(&mut self) {
        if self.first.as_ref().is_some_and(Parked::is_current) {
            self.first = None;
        } else {
            self.more.retain(|task| !task.is_current());
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        usize::from(self.first.is_some()) + self.more.len()
    }
}

/// Reactor state for a socket. A token also identifies the connection to
/// the scheduler before a blocked operation needs readiness notifications.
pub struct IoSource {
    token: usize,
    watched: AtomicU8,
    read: Mutex<Readiness>,
    write: Mutex<Readiness>,
}

// Only the socket owner changes the subscription, under its socket mutex.
// Final drop owns the socket exclusively. The poller uses just the token.
const UNWATCHED: u8 = 0;
const WATCH_READ: u8 = 1;
const WATCH_BOTH: u8 = 2;

impl IoSource {
    fn new(watched: u8) -> Arc<Self> {
        Arc::new(Self {
            token: reactor().next_token.fetch_add(1, Ordering::Relaxed),
            watched: AtomicU8::new(watched),
            read: Mutex::new(Readiness::default()),
            write: Mutex::new(Readiness::default()),
        })
    }

    // The direction lock spans the failed probe, installation and waiter
    // registration. epoll checks the current state on both ADD and MOD.
    // Publish the token before ADD so even an immediate edge finds us.
    fn watch(self: &Arc<Self>, socket: &mut TcpStream, required: u8) -> io::Result<()> {
        let current = self.watched.load(Ordering::Relaxed);
        if current >= required {
            return Ok(());
        }
        let r = reactor();
        let interest = if required == WATCH_READ {
            Interest::READABLE
        } else {
            Interest::READABLE | Interest::WRITABLE
        };
        let token = Token(self.token);
        if current == UNWATCHED {
            r.sources.lock().expect("reactor sources").insert(self.token, Arc::clone(self));
            if let Err(error) = r.registry.register(socket, token, interest) {
                r.sources.lock().expect("reactor sources").remove(&self.token);
                return Err(error);
            }
        } else {
            r.registry.reregister(socket, token, interest)?;
        }
        self.watched.store(required, Ordering::Relaxed);
        Ok(())
    }
}

/// Registration order breaks deadline ties. Keeping both parts of the key
/// lets a cancelling task remove its own entry in logarithmic time.
type TimerKey = (Instant, u64);

#[derive(Default)]
struct Timers {
    pending: BTreeMap<TimerKey, Parked>,
    next_seq: u64,
}

impl Timers {
    fn first(&self) -> Option<Instant> {
        self.pending.first_key_value().map(|(&(deadline, _), _)| deadline)
    }

    fn insert(&mut self, deadline: Instant, waiter: Parked) -> (TimerKey, bool) {
        let earlier = self.first().is_none_or(|first| deadline < first);
        let key = (deadline, self.next_seq);
        self.next_seq += 1;
        self.pending.insert(key, waiter);
        (key, earlier)
    }

    fn expire(&mut self, now: Instant, due: &mut Vec<Parked>) {
        while let Some(entry) = self.pending.first_entry() {
            if entry.key().0 > now {
                break;
            }
            let waiter = entry.remove();
            waiter.disarm_timer();
            due.push(waiter);
        }
    }
}

#[derive(Default)]
#[repr(align(64))]
struct TimerLane(Mutex<Timers>);

// While a worker keeps adding later deadlines, only its own queue changes.
// At most one deadline per queue is visible to the reactor's poll decision.
struct TimerQueues {
    lanes: Box<[TimerLane]>,
    earliest: Mutex<BTreeSet<(Instant, usize)>>,
    sequence: AtomicU64,
}

impl TimerQueues {
    fn new(count: usize) -> Self {
        Self {
            lanes: (0..count).map(|_| TimerLane::default()).collect(),
            earliest: Mutex::new(BTreeSet::new()),
            sequence: AtomicU64::new(0),
        }
    }

    fn first(&self) -> Option<Instant> {
        if self.lanes.len() == 1 {
            self.lanes[0].0.lock().expect("reactor timers").first()
        } else {
            self.earliest.lock().expect("timer deadlines").first().map(|key| key.0)
        }
    }

    // Called under the lane lock. Never hold the deadline index while
    // acquiring a lane, including when expiry races cancellation.
    fn update(&self, index: usize, before: Option<Instant>, after: Option<Instant>) -> bool {
        if before == after {
            return false;
        }
        let mut first = self.earliest.lock().expect("timer deadlines");
        let earlier = after.is_some_and(|new| first.first().is_none_or(|old| new < old.0));
        if let Some(old) = before {
            let removed = first.remove(&(old, index));
            debug_assert!(removed);
        }
        if let Some(new) = after {
            first.insert((new, index));
        }
        earlier
    }

    fn register(&self, deadline: Instant, task: Parked) -> (TimerRegistration<'_>, bool) {
        if self.lanes.len() == 1 {
            return TimerRegistration::new(&self.lanes[0].0, deadline, task);
        }
        // Keep this lane in the registration so cancellation retracts
        // from the original queue even if the task later migrates.
        self.register_at(scheduler::worker_index() % self.lanes.len(), deadline, task)
    }

    fn register_at(
        &self,
        index: usize,
        deadline: Instant,
        task: Parked,
    ) -> (TimerRegistration<'_>, bool) {
        let queue = &self.lanes[index].0;
        let mut lane = queue.lock().expect("reactor timers");
        let old = lane.first();
        let key = (deadline, self.sequence.fetch_add(1, Ordering::Relaxed));
        lane.pending.insert(key, task.arm_timer());
        let earlier =
            old.is_none_or(|time| time > deadline) && self.update(index, old, Some(deadline));
        (TimerRegistration { queue, key, task, source: Some((self, index)) }, earlier)
    }

    fn expire(&self, now: Instant, ready: &mut Vec<Parked>) {
        if self.lanes.len() == 1 {
            self.lanes[0].0.lock().expect("reactor timers").expire(now, ready);
            return;
        }
        let mut due = Vec::new();
        loop {
            let first = self.earliest.lock().expect("timer deadlines").first().copied();
            let Some((deadline, index)) = first else { break };
            if deadline > now {
                break;
            }
            let mut lane = self.lanes[index].0.lock().expect("reactor timers");
            let old = lane.first();
            while let Some(entry) = lane.pending.first_entry() {
                if entry.key().0 > now {
                    break;
                }
                let (key, waiter) = entry.remove_entry();
                waiter.disarm_timer();
                due.push((key, waiter));
            }
            self.update(index, old, lane.first());
        }
        due.sort_unstable_by_key(|entry| entry.0);
        ready.extend(due.into_iter().map(|(_, task)| task));
    }
}

/// The global reactor: a poll driver plus a cloned `Registry`
/// (used by workers to register their sockets), a `Waker` (to interrupt a poll when
/// a sooner timer arrives), the token→source table, and the pending timers.
struct Reactor {
    registry: Registry,
    waker: Waker,
    sources: Mutex<HashMap<usize, Arc<IoSource>>>,
    next_token: AtomicUsize,
    timers: TimerQueues,
    worker_poll: Option<Mutex<WorkerPoll>>,
}

struct WorkerPoll {
    poll: Poll,
    events: Events,
    ready: Vec<Parked>,
}

static REACTOR: OnceLock<Reactor> = OnceLock::new();

/// Select a poll driver on first use. Linux scheduler tasks can share one
/// poller across the pool. A reactor created before the pool starts retains
/// a dedicated thread.
fn reactor() -> &'static Reactor {
    REACTOR.get().unwrap_or_else(install_reactor)
}

#[cold]
fn install_reactor() -> &'static Reactor {
    let installed = REACTOR.get_or_init(|| {
        let poll = Poll::new().expect("create the network reactor poll");
        let registry = poll.registry().try_clone().expect("clone the reactor registry");
        let waker = Waker::new(poll.registry(), WAKER_TOKEN).expect("create the reactor waker");
        let worker_poll = if scheduler::has_single_worker()
            || (cfg!(target_os = "linux") && scheduler::in_task())
        {
            Some(Mutex::new(WorkerPoll {
                poll,
                events: Events::with_capacity(256),
                ready: Vec::new(),
            }))
        } else {
            std::thread::Builder::new()
                .name("fai-reactor".to_owned())
                .spawn(move || reactor_loop(poll))
                .expect("spawn the network reactor thread");
            None
        };
        Reactor {
            registry,
            waker,
            sources: Mutex::new(HashMap::new()),
            next_token: AtomicUsize::new(1),
            timers: TimerQueues::new(scheduler::timer_queue_count()),
            worker_poll,
        }
    });
    // Wake the pool after publishing the selector. Waiting workers
    // recheck the same publication before entering the condition wait.
    if shared_waits() {
        scheduler::poll_installed();
    }
    installed
}

/// Interrupt the worker poll when another thread queues runnable work.
pub(crate) fn wake_worker_poll() {
    if let Some(reactor) = REACTOR.get()
        && reactor.worker_poll.is_some()
    {
        let _ = reactor.waker.wake();
    }
}

pub(crate) fn shared_waits() -> bool {
    cfg!(target_os = "linux")
        && !scheduler::has_single_worker()
        && REACTOR.get().is_some_and(|reactor| reactor.worker_poll.is_some())
}

// Only one worker may have observed the alarm for a nearer deadline. If
// it starts a task instead of waiting again, pass the alarm to a peer.
// A wake with no work just re-enters the wait with the current timeout.
pub(crate) fn handoff_timeout() {
    if shared_waits() && next_timeout().is_some() && scheduler::worker_is_polling() {
        wake_worker_poll();
    }
}

/// A waiting worker can return with one ready task already in hand.
pub(crate) enum IdlePoll {
    Unavailable,
    Driven(Option<Parked>),
}

/// Decide which wait to use from one snapshot of the installed reactor.
/// Never hold the busy poll driver's mutex across a shared pool wait.
pub(crate) fn poll_on_idle() -> IdlePoll {
    let Some(reactor) = REACTOR.get() else { return IdlePoll::Unavailable };
    let Some(driver) = &reactor.worker_poll else { return IdlePoll::Unavailable };
    #[cfg(target_os = "linux")]
    if !scheduler::has_single_worker() {
        return IdlePoll::Driven(if scheduler::begin_poll() {
            shared_wait::wait(reactor)
        } else {
            None
        });
    }
    if poll_worker(driver, true) { IdlePoll::Driven(None) } else { IdlePoll::Unavailable }
}

/// Service ready events without blocking a worker that still has runnable tasks.
pub(crate) fn poll_ready() {
    if let Some(driver) = REACTOR.get().and_then(|reactor| reactor.worker_poll.as_ref()) {
        poll_worker(driver, false);
    }
}

fn poll_worker(driver: &Mutex<WorkerPoll>, block: bool) -> bool {
    let mut driver = match driver.try_lock() {
        Ok(driver) => driver,
        Err(std::sync::TryLockError::WouldBlock) => return false,
        Err(std::sync::TryLockError::Poisoned(_)) => panic!("worker reactor poll"),
    };
    // The driver can first appear after the worker's empty queue search.
    // Never skip a nonblocking fairness poll while the queue is busy.
    if block && !scheduler::begin_poll() {
        return true;
    }
    let WorkerPoll { poll, events, ready } = &mut *driver;
    let timeout = if block { next_timeout() } else { Some(Duration::ZERO) };
    let _ = poll.poll(events, timeout);
    let interrupted = events.iter().any(|event| event.token() == WAKER_TOKEN);
    if block || interrupted {
        scheduler::poll_returned(block);
    }
    dispatch_events(events, ready);
    if !block && interrupted {
        handoff_timeout();
    }
    true
}

#[cfg(target_os = "linux")]
mod shared_wait;

/// The duration until the earliest pending timer's deadline (zero if one is already
/// due), or `None` if there are no timers — the poll timeout for the next iteration.
fn next_timeout() -> Option<Duration> {
    let delay =
        reactor().timers.first().map(|deadline| deadline.saturating_duration_since(Instant::now()));
    #[cfg(target_os = "linux")]
    if let Some(next) = timer_packets::next() {
        return Some(delay.map_or(next, |d| d.min(next)));
    }
    delay
}

struct TimerRegistration<'a> {
    queue: &'a Mutex<Timers>,
    source: Option<(&'a TimerQueues, usize)>,
    key: TimerKey,
    task: Parked,
}

impl<'a> TimerRegistration<'a> {
    fn new(queue: &'a Mutex<Timers>, deadline: Instant, task: Parked) -> (Self, bool) {
        let (key, earlier) =
            queue.lock().expect("reactor timers").insert(deadline, task.arm_timer());
        (Self { queue, key, task, source: None }, earlier)
    }
}

impl Drop for TimerRegistration<'_> {
    fn drop(&mut self) {
        // Cancellation, unwinding or an unrelated wake right at the deadline
        // can beat the reactor. Only retract a still-pending registration.
        if self.task.timer_waiting() {
            let mut timers = self.queue.lock().expect("reactor timers");
            let old = timers.first();
            if let Some(waiter) = timers.pending.remove(&self.key) {
                waiter.disarm_timer();
                if let Some((queues, index)) = self.source {
                    queues.update(index, old, timers.first());
                }
            }
        }
    }
}

/// Parks the current task until `deadline` or sticky cancellation. Unrelated
/// wakes recheck both conditions with the same registered timer. The registration
/// is removed on every exit, including unwinding.
pub fn sleep_until(deadline: Instant) {
    if scheduler::is_cancelled() || Instant::now() >= deadline {
        return;
    }
    let r = reactor();
    let (_registration, earlier) = r.timers.register(deadline, scheduler::current_parked());
    if earlier {
        let _ = r.waker.wake();
    }
    while !scheduler::is_cancelled() && Instant::now() < deadline {
        scheduler::park();
    }
}

/// Sleeps for a duration inside a task. Durations beyond the platform's Instant
/// range are split into representable intervals rather than overflowing a deadline.
pub fn sleep_for(mut duration: Duration) {
    while !duration.is_zero() && !scheduler::is_cancelled() {
        let (interval, deadline) = representable_interval(Instant::now(), duration);
        if interval.is_zero() {
            // No later Instant is representable: saturate at the current instant.
            return;
        }
        sleep_until(deadline);
        duration -= interval;
    }
}

fn representable_interval(now: Instant, mut duration: Duration) -> (Duration, Instant) {
    loop {
        if let Some(deadline) = now.checked_add(duration) {
            return (duration, deadline);
        }
        duration /= 2;
    }
}

/// The reactor thread: poll for readiness (bounded by the nearest timer deadline)
/// forever, firing due timers and waking tasks waiting on each ready direction of
/// each signalled socket.
fn reactor_loop(mut poll: Poll) -> ! {
    let mut events = Events::with_capacity(256);
    let mut ready = Vec::new();
    loop {
        // Poll until a socket is ready or the nearest timer is due (whichever first);
        // a sooner timer registered mid-poll wakes us early via the reactor's `Waker`.
        if let Err(e) = poll.poll(&mut events, next_timeout())
            && e.kind() != io::ErrorKind::Interrupted
        {
            // Not actionable here; loop to fire any due timers and poll again.
        }
        dispatch_events(&events, &mut ready);
    }
}

fn dispatch_events(events: &Events, ready: &mut Vec<Parked>) {
    reactor().timers.expire(Instant::now(), ready);
    for event in events.iter() {
        deliver(
            event.token().0,
            event.is_readable() || event.is_read_closed() || event.is_error(),
            event.is_writable() || event.is_write_closed() || event.is_error(),
            ready,
        );
    }
    let _ = publish(ready, false);
}

fn deliver(token: usize, read: bool, write: bool, ready: &mut Vec<Parked>) {
    if token == WAKER_TOKEN.0 {
        return;
    }
    let source = reactor().sources.lock().expect("reactor sources").get(&token).cloned();
    let Some(source) = source else { return };
    if read {
        ready.extend(take_ready(&source.read));
    }
    if write {
        ready.extend(take_ready(&source.write));
    }
}

fn publish(ready: &mut Vec<Parked>, available: bool) -> Option<Parked> {
    // No readiness or timer locks are held across scheduler notification.
    let picked = scheduler::publish_ready(ready.drain(..), available);
    // A large timer wave or sockets with many waiters must not pin storage
    // proportional to the historical peak on the reactor thread.
    if ready.capacity() > 512 {
        *ready = Vec::new();
    }
    picked
}

/// Latches a direction ready and wakes all its current operations. Each retries
/// its own syscall; another operation consuming the readiness simply makes it
/// wait again with a fresh registration.
fn wake_direction(dir: &Mutex<Readiness>) {
    scheduler::unpark_many(take_ready(dir));
}

fn take_ready(dir: &Mutex<Readiness>) -> impl Iterator<Item = Parked> + use<> {
    let waiters = {
        let mut r = dir.lock().expect("reactor readiness");
        r.ready = true;
        std::mem::take(&mut r.waiters)
    };
    waiters.first.into_iter().chain(waiters.more)
}

/// Registers `source` with the reactor for readable+writable readiness, returning
/// its [`IoSource`]. The reactor starts on the first call.
pub fn register<S: Source>(source: &mut S) -> io::Result<Arc<IoSource>> {
    let r = reactor();
    let io = IoSource::new(WATCH_BOTH);
    // Publish the token before registering so an immediate readiness event
    // cannot arrive before the source table entry exists.
    r.sources.lock().expect("reactor sources").insert(io.token, Arc::clone(&io));
    if let Err(error) =
        r.registry.register(source, Token(io.token), Interest::READABLE | Interest::WRITABLE)
    {
        r.sources.lock().expect("reactor sources").remove(&io.token);
        return Err(error);
    }
    Ok(io)
}

/// Deregisters a source (on socket close): drop the poll registration and forget
/// its [`IoSource`]. Best-effort — a deregister error cannot be acted on.
pub fn deregister<S: Source>(io: &Arc<IoSource>, source: &mut S) {
    if cfg!(target_os = "linux") && io.watched.load(Ordering::Relaxed) == UNWATCHED {
        return;
    }
    let r = reactor();
    let _ = r.registry.deregister(source);
    r.sources.lock().expect("reactor sources").remove(&io.token);
    wake_direction(&io.read);
    wake_direction(&io.write);
}

/// Parks the current task until `io` is readable. Must be called inside a task,
/// and only **after** attempting the operation and observing it would block —
/// never as a bare wait. An edge-triggered poll need not report readiness that
/// predates registration, so a wait that has not first confirmed the operation
/// would block (e.g. by a `WouldBlock` or a `NotConnected` probe) can park forever.
#[cfg(test)]
fn wait_readable(io: &Arc<IoSource>) {
    wait(&io.read);
}

/// Parks the current task until `io` is writable (e.g. a connect completes or send
/// buffer space frees). Must be called inside a task, and only after the operation
/// has been attempted and would block (see [`wait_readable`]).
#[cfg(test)]
fn wait_writable(io: &Arc<IoSource>) {
    wait(&io.write);
}

/// The shared wait for one direction: consume a pending readiness edge if one
/// already arrived, else register this operation and park until the reactor wakes
/// us. The waiter's lock is released before parking, so a racing wake is not lost.
#[cfg(test)]
fn wait(dir: &Mutex<Readiness>) {
    wait_locked(dir, dir.lock().expect("reactor readiness"));
}

/// Keeps a failed nonblocking syscall and its waiter registration atomic with
/// respect to readiness delivery and other operations on the same direction.
fn try_io<T>(dir: &Mutex<Readiness>, attempt: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let mut readiness = dir.lock().expect("reactor readiness");
    let result = attempt();
    if result.as_ref().is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock) {
        // A delivered edge predates this failed probe and is now stale. A new
        // delivery cannot acquire the lock until the waiter is registered.
        readiness.ready = false;
        wait_locked(dir, readiness);
    }
    result
}

fn wait_locked(dir: &Mutex<Readiness>, mut r: MutexGuard<'_, Readiness>) {
    if r.ready {
        // An edge arrived between the failed probe and this wait.
        r.ready = false;
        return;
    }
    r.waiters.push(scheduler::current_parked());
    drop(r);
    scheduler::park();
    // A task has a single coroutine and cannot register its next wait until
    // this one returns. Cancellation or a spurious wake can leave our own
    // entry queued. Remove it without consuming a newer edge or another task.
    dir.lock().expect("reactor readiness").waiters.remove_current();
}

// ---------------------------------------------------------------------------
// TCP sockets: the `Net` capability's runtime operations.
// ---------------------------------------------------------------------------
//
// A `Listener`/`Connection` Fai value is a reference-counted heap cell
// (`KIND_NET`) whose slot owns a raw `Arc<NetObject>` (the mio socket plus its
// reactor registration); the free path drops that `Arc`, whose `Drop`
// deregisters the socket and closes its fd. Each operation runs on the calling
// task (a program that uses `Net` runs on the scheduler), performing the syscall
// itself and parking on the reactor when it would block — so I/O runs in parallel
// across workers and only readiness wakeups cross to the reactor thread.

use std::io::Write;
use std::mem::ManuallyDrop;
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, ToSocketAddrs};

use mio::net::{TcpListener, TcpStream, UdpSocket};

use crate::{Value, err_result, ok_result};

/// The reactor-side state of a network socket, owned by its Fai handle cell.
enum NetObject {
    Listener { sock: Mutex<TcpListener>, src: Arc<IoSource> },
    Conn { sock: Mutex<TcpStream>, src: Arc<IoSource> },
    Udp { sock: Mutex<UdpSocket>, src: Arc<IoSource> },
}

impl Drop for NetObject {
    fn drop(&mut self) {
        // Deregister from the reactor (remove the sources-map entry and the poll
        // registration) before the mio socket's own `Drop` closes the fd.
        match self {
            NetObject::Listener { sock, src } => {
                if let Ok(s) = sock.get_mut() {
                    deregister(src, s);
                }
            }
            NetObject::Conn { sock, src } => {
                if let Ok(s) = sock.get_mut() {
                    deregister(src, s);
                }
            }
            NetObject::Udp { sock, src } => {
                if let Ok(s) = sock.get_mut() {
                    deregister(src, s);
                }
            }
        }
    }
}

/// Resolves `host:port` to socket addresses. An IP literal is parsed inline (no
/// blocking); a hostname is resolved on the blocking pool (DNS may block), parking
/// the calling task. Must be called inside a task for the hostname path.
fn resolve_addrs(host: String, port: u16) -> Result<Vec<SocketAddr>, String> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    crate::scheduler::run_blocking(Box::new(move || resolve_socket_addrs((host.as_str(), port))))
}

fn resolve_socket_addrs(address: impl ToSocketAddrs) -> Result<Vec<SocketAddr>, String> {
    address.to_socket_addrs().map(Iterator::collect).map_err(|e| e.to_string())
}

/// UDP chooses one destination; TCP retains its candidate list until connected.
fn resolve_addr(host: String, port: u16) -> Result<SocketAddr, String> {
    resolve_addrs(host, port)?.into_iter().next().ok_or_else(|| "no address for host".to_owned())
}

/// Wraps socket state as a Fai `KIND_NET` value owning the `Arc`.
fn net_handle_value(obj: NetObject) -> Value {
    let raw = Arc::into_raw(Arc::new(obj)) as usize as i64;
    let p = crate::alloc_obj(crate::HEADER_SIZE + 8, std::ptr::addr_of!(crate::FAI_NET_DESC));
    // SAFETY: `p` has room for the header and one slot.
    unsafe { crate::write_i64(p, crate::HANDLE_PTR_OFFSET, raw) };
    crate::from_obj(p)
}

/// Releases the `Arc<NetObject>` a dead socket cell owned (called by `free_obj`).
pub(crate) fn drop_net_handle(raw: i64) {
    // SAFETY: `raw` came from `Arc::into_raw` in `net_handle_value`.
    drop(unsafe { Arc::from_raw(raw as usize as *const NetObject) });
}

/// Borrows the `Arc<NetObject>` from a socket value without consuming a reference
/// (the reference stays owned by the cell, released when the cell is dropped).
fn net_of(v: Value) -> ManuallyDrop<Arc<NetObject>> {
    // SAFETY: `v` is a live `KIND_NET` cell whose slot holds the `Arc` pointer.
    let raw = unsafe { crate::read_i64(crate::as_obj(v), crate::HANDLE_PTR_OFFSET) };
    ManuallyDrop::new(unsafe { Arc::from_raw(raw as usize as *const NetObject) })
}

/// Report the actual numeric peer for protocol cancellation side channels.
#[unsafe(no_mangle)]
pub extern "C" fn fai_net_peer(value: Value) -> Value {
    let result = match &**net_of(value) {
        NetObject::Conn { sock, .. } => {
            sock.lock().expect("socket lock").peer_addr().map_err(|e| e.to_string())
        }
        _ => Err("expected a TCP connection".into()),
    };
    crate::fai_drop(value);
    match result {
        Err(error) => err_result(&error),
        Ok(peer) => {
            let fields = [
                crate::make_string(peer.ip().to_string().as_bytes()),
                crate::fai_box_int(i64::from(peer.port())),
            ];
            ok_result(crate::compact_value::<0, 2>(fields))
        }
    }
}

/// Decodes and consumes a uniform Int port before any network operation.
fn take_port(port: Value) -> Result<u16, &'static str> {
    let value = crate::unbox_int(port);
    crate::fai_drop(port);
    u16::try_from(value).map_err(|_| "port must be in 0..65535")
}

#[cfg(target_os = "linux")]
fn bind_listener(addr: SocketAddr, reuse_port: bool) -> io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};

    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    socket.set_nonblocking(true)?;
    socket.set_reuse_address(true)?;
    // Linux requires every participant, including the first listener, to
    // request port sharing before bind. Ordinary listeners stay exclusive.
    if reuse_port {
        socket.set_reuse_port(true)?;
    }
    socket.bind(&addr.into())?;
    // The kernel clamps the backlog to this network namespace's somaxconn.
    socket.listen(i32::MAX)?;
    Ok(TcpListener::from_std(socket.into()))
}

#[cfg(not(target_os = "linux"))]
fn bind_listener(addr: SocketAddr, reuse_port: bool) -> io::Result<TcpListener> {
    if reuse_port {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "TCP port sharing requires Linux"));
    }
    TcpListener::bind(addr)
}

/// `Net.listen`: bind and listen on `0.0.0.0:port` (port `0` picks a free one).
/// Returns `Result Listener String`. The port is a checked uniform `Int`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_net_listen(port: Value) -> Value {
    listen(port, false)
}

/// `Wire.reusePortNet.listen`: require a shared Linux TCP port, or fail.
#[unsafe(no_mangle)]
pub extern "C" fn fai_net_listen_reuse_port(port: Value) -> Value {
    listen(port, true)
}

fn listen(port: Value, reuse_port: bool) -> Value {
    let p = match take_port(port) {
        Ok(port) => port,
        Err(error) => return err_result(error),
    };
    let addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, p));
    match bind_listener(addr, reuse_port) {
        Ok(mut sock) => match register(&mut sock) {
            Ok(src) => {
                ok_result(net_handle_value(NetObject::Listener { sock: Mutex::new(sock), src }))
            }
            Err(e) => err_result(&e.to_string()),
        },
        Err(e) => err_result(&e.to_string()),
    }
}

/// `Net.localPort`: the port a listener is bound to (`0` if unavailable). Consumes
/// the listener reference.
#[unsafe(no_mangle)]
pub extern "C" fn fai_net_local_port(listener: Value) -> Value {
    let port = {
        let obj = net_of(listener);
        match &**obj {
            NetObject::Listener { sock, .. } => {
                sock.lock().expect("listener lock").local_addr().map_or(0, |a| a.port())
            }
            NetObject::Conn { .. } | NetObject::Udp { .. } => 0,
        }
    };
    crate::fai_drop(listener);
    crate::fai_box_int(i64::from(port))
}

/// `Net.accept`: accept the next connection (parking until one arrives). Returns
/// `Result Connection String`. Consumes the listener reference (callers re-use the
/// listener through the ordinary reference-count duplication).
#[unsafe(no_mangle)]
pub extern "C" fn fai_net_accept(listener: Value) -> Value {
    let result = {
        let obj = net_of(listener);
        match &**obj {
            NetObject::Listener { sock, src } => accept_loop(sock, src),
            NetObject::Conn { .. } | NetObject::Udp { .. } => {
                Err("accept: handle is not a listener".to_owned())
            }
        }
    };
    crate::fai_drop(listener);
    match result {
        Ok(conn) => ok_result(net_handle_value(conn)),
        Err(e) => err_result(&e),
    }
}

fn accept_loop(sock: &Mutex<TcpListener>, src: &Arc<IoSource>) -> Result<NetObject, String> {
    let (mut stream, _) =
        accept_pending(|| try_io(&src.read, || sock.lock().expect("listener lock").accept()))?;
    // A short reply can follow other unacknowledged bytes, for example a TLS
    // session ticket. An unavailable socket hint must still allow the connection.
    let _ = stream.set_nodelay(true);
    let csrc = if cfg!(target_os = "linux") {
        IoSource::new(UNWATCHED)
    } else {
        register(&mut stream).map_err(|e| e.to_string())?
    };
    Ok(NetObject::Conn { sock: Mutex::new(stream), src: csrc })
}

// A peer can leave the accept queue before the native call finishes. Its
// failure consumes just that entry. Probe the listener again before
// waiting for another edge, checking for cancellation on every attempt.
fn accept_pending<T>(mut attempt: impl FnMut() -> io::Result<T>) -> Result<T, String> {
    loop {
        if scheduler::is_cancelled() {
            return Err(scheduler::CANCELLED_MESSAGE.to_owned());
        }
        match attempt() {
            Ok(connection) => return Ok(connection),
            Err(e) => match e.kind() {
                io::ErrorKind::WouldBlock
                | io::ErrorKind::Interrupted
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::ConnectionReset => {}
                _ => return Err(e.to_string()),
            },
        }
    }
}

/// `Net.connect`: connect to `host:port` (resolving a hostname on the blocking
/// pool) without blocking a worker. Tries resolved addresses in order until one
/// connects or the task is cancelled. Returns `Result Connection String`.
/// Consumes `host`; `port` is a checked uniform `Int`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_net_connect(host: Value, port: Value) -> Value {
    // SAFETY: `host` is a boxed `String`.
    let h = unsafe { crate::string_str(host) }.to_owned();
    crate::fai_drop(host);
    let p = match take_port(port) {
        Ok(port) => port,
        Err(error) => return err_result(error),
    };
    if scheduler::is_cancelled() {
        return err_result(scheduler::CANCELLED_MESSAGE);
    }
    match resolve_addrs(h, p).and_then(|addrs| connect_candidates(addrs, connect_address)) {
        Ok(connection) => ok_result(net_handle_value(connection)),
        Err(error) => err_result(&error),
    }
}

/// A failed attempt has released its resources before the next begins. The
/// caller's cancellation applies to the whole sequence, including empty results.
fn connect_candidates<T>(
    addresses: Vec<SocketAddr>,
    mut connect: impl FnMut(SocketAddr) -> Result<T, String>,
) -> Result<T, String> {
    let mut last_error = "no address for host".to_owned();
    for addr in addresses {
        if scheduler::is_cancelled() {
            return Err(scheduler::CANCELLED_MESSAGE.to_owned());
        }
        match connect(addr) {
            Ok(connection) => return Ok(connection),
            Err(error) => last_error = error,
        }
    }
    if scheduler::is_cancelled() {
        return Err(scheduler::CANCELLED_MESSAGE.to_owned());
    }
    Err(last_error)
}

fn connect_address(addr: SocketAddr) -> Result<NetObject, String> {
    connect_address_with(addr, register)
}

fn connect_address_with(
    addr: SocketAddr,
    register_socket: impl FnOnce(&mut TcpStream) -> io::Result<Arc<IoSource>>,
) -> Result<NetObject, String> {
    let mut stream = TcpStream::connect(addr).map_err(|e| e.to_string())?;
    let src = register_socket(&mut stream).map_err(|e| e.to_string())?;
    // Install the registration's owner before any completion check can fail or
    // cancel; dropping a failed candidate closes and deregisters it.
    let mut connection = NetObject::Conn { sock: Mutex::new(stream), src };
    if let NetObject::Conn { sock, src } = &mut connection {
        finish_connect(sock.get_mut().expect("connection lock"), src)?;
    }
    Ok(connection)
}

/// Waits for a registered non-blocking connect while its caller owns the socket
/// and registration. Probe completion before parking so an edge that predates
/// registration cannot hang, and check `take_error` for asynchronous failures.
fn finish_connect(stream: &mut TcpStream, src: &Arc<IoSource>) -> Result<(), String> {
    loop {
        if scheduler::is_cancelled() {
            return Err(scheduler::CANCELLED_MESSAGE.to_owned());
        }
        let readiness = src.write.lock().expect("reactor readiness");
        if let Some(error) = stream.take_error().map_err(|e| e.to_string())? {
            return Err(error.to_string());
        }
        if is_connected(stream).map_err(|e| e.to_string())? {
            return Ok(());
        }
        wait_locked(&src.write, readiness);
    }
}

/// Reports whether a non-blocking TCP handshake has finished.
/// On Windows, Winsock can satisfy `getpeername` before connecting finishes, so
/// query `SO_CONNECT_TIME` instead: it stays `u32::MAX` (or `WSAENOTCONN`) until
/// the socket is connected, then reports elapsed whole seconds.
#[cfg(windows)]
fn is_connected(stream: &TcpStream) -> io::Result<bool> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        SO_CONNECT_TIME, SOCKET, SOCKET_ERROR, SOL_SOCKET, WSAENOTCONN, WSAGetLastError, getsockopt,
    };

    let mut seconds: u32 = u32::MAX;
    let mut len: i32 = std::mem::size_of::<u32>() as i32;
    // SAFETY: `stream` owns a live Winsock handle for this call, and `seconds`
    // and `len` are valid initialized stack storage matching `SO_CONNECT_TIME`.
    let rc = unsafe {
        getsockopt(
            stream.as_raw_socket() as SOCKET,
            SOL_SOCKET,
            SO_CONNECT_TIME,
            (&raw mut seconds).cast::<u8>(),
            &raw mut len,
        )
    };
    if rc == SOCKET_ERROR {
        // SAFETY: called immediately after the failing Winsock call on this thread.
        let code = unsafe { WSAGetLastError() };
        if code == WSAENOTCONN {
            return Ok(false);
        }
        return Err(io::Error::from_raw_os_error(code));
    }
    Ok(seconds != u32::MAX)
}

#[cfg(not(windows))]
fn is_connected(stream: &TcpStream) -> io::Result<bool> {
    match stream.peer_addr() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotConnected => Ok(false),
        Err(e) => Err(e),
    }
}

// A successful send has the same one-field value for every socket. The
// scheduler's ownership operations support permanent data cells, including
// across task boundaries. An inline caller can still require a fresh cell.
fn send_success() -> Value {
    if scheduler::in_task() { permanent_success() } else { ok_result(crate::FAI_UNIT) }
}

fn permanent_success() -> Value {
    #[repr(C)]
    struct Success {
        header: AtomicU64,
        unit: Value,
    }
    const _: () = assert!(std::mem::offset_of!(Success, unit) == crate::COMPACT_FIELDS_OFFSET);
    static SUCCESS: Success = Success {
        header: AtomicU64::new(
            crate::compact_data_metadata(0, 1, 0).expect("compact Ok") | crate::IMMORTAL_RC,
        ),
        unit: crate::FAI_UNIT,
    };
    crate::from_obj((&raw const SUCCESS).cast_mut().cast())
}

/// `Net.send`: write all of `bytes` to a connection (parking while the send buffer
/// is full). Returns `Result Unit String`. Consumes both operands.
#[unsafe(no_mangle)]
pub extern "C" fn fai_net_send(conn: Value, bytes: Value) -> Value {
    let result = {
        let obj = net_of(conn);
        match &**obj {
            NetObject::Conn { sock, src } => {
                // SAFETY: `bytes` is a boxed `Bytes`; the slice is valid until the
                // owned `bytes` reference is dropped below.
                let data = unsafe { crate::bytes_bytes(bytes) };
                send_loop(&obj, sock, src, data)
            }
            NetObject::Listener { .. } | NetObject::Udp { .. } => {
                Err("send: handle is not a connection".to_owned())
            }
        }
    };
    crate::fai_drop(conn);
    crate::fai_drop(bytes);
    match result {
        Ok(()) => send_success(),
        Err(e) => err_result(&e),
    }
}

fn batched_send(object: &Arc<NetObject>, chunks: &[io::IoSlice<'_>]) -> Option<io::Result<usize>> {
    #[cfg(target_os = "linux")]
    {
        small_writes::send(object, chunks)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (object, chunks);
        None
    }
}

// Probe under the direction's readiness lock. Both directions take the same
// socket lock, so a write cannot race the reader's first registration.
fn tcp_probe(
    sock: &Mutex<TcpStream>,
    src: &Arc<IoSource>,
    required: u8,
    attempt: impl FnOnce(&mut TcpStream) -> io::Result<usize>,
) -> io::Result<usize> {
    let mut stream = sock.lock().expect("connection lock");
    let result = attempt(&mut stream);
    if cfg!(target_os = "linux")
        && result.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
    {
        // A failed registration cannot authorize a wait, even if the
        // operating system reports WouldBlock for the control operation.
        src.watch(&mut stream, required).map_err(io::Error::other)?;
    }
    result
}

fn try_write(
    sock: &Mutex<TcpStream>,
    src: &Arc<IoSource>,
    attempt: impl FnOnce(&mut TcpStream) -> io::Result<usize>,
) -> io::Result<usize> {
    try_io(&src.write, || tcp_probe(sock, src, WATCH_BOTH, attempt))
}

fn send_loop(
    object: &Arc<NetObject>,
    sock: &Mutex<TcpStream>,
    src: &Arc<IoSource>,
    data: &[u8],
) -> Result<(), String> {
    let mut written = 0;
    let mut direct = false;
    while written < data.len() {
        if scheduler::is_cancelled() {
            return Err(scheduler::CANCELLED_MESSAGE.to_owned());
        }
        let remaining = &data[written..];
        // A Windows IoSlice cannot describe a buffer larger than u32::MAX.
        // Direct sends there retain the original slice throughout.
        let batched = if cfg!(target_os = "linux") {
            batched_send(object, &[io::IoSlice::new(remaining)])
        } else {
            None
        };
        direct = batched.is_none();
        let res = batched.unwrap_or_else(|| try_write(sock, src, |s| s.write(remaining)));
        match res {
            Ok(0) => return Err("send: connection closed".to_owned()),
            Ok(n) => written += n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    if direct {
        scheduler::note_tcp_write(src.token);
    }
    Ok(())
}

/// Send ordered byte chunks without constructing one contiguous buffer. The
/// owned list keeps every slice live across partial writes and task suspension.
#[unsafe(no_mangle)]
pub extern "C" fn fai_net_send_many(conn: Value, chunks: Value) -> Value {
    let result = {
        let object = net_of(conn);
        match &**object {
            NetObject::Conn { sock, src } => {
                let mut wrote = false;
                let result = send_many_chunks(chunks, |batch| {
                    if let Some(result) = batched_send(&object, batch) {
                        wrote = false;
                        return result;
                    }
                    wrote = true;
                    try_write(sock, src, |s| send_vectored(s, batch))
                });
                if wrote && result.is_ok() {
                    scheduler::note_tcp_write(src.token);
                }
                result
            }
            NetObject::Listener { .. } | NetObject::Udp { .. } => {
                Err("send: handle is not a connection".to_owned())
            }
        }
    };
    crate::fai_drop(conn);
    crate::fai_drop(chunks);
    match result {
        Ok(()) => send_success(),
        Err(error) => err_result(&error),
    }
}

// Linux supports 1024 iovecs. Use a bounded fraction to keep large responses
// together without growing the batch with the body or allocating a Vec.
// Other targets keep the portable vector count.
const GATHER_BATCH: usize = if cfg!(target_os = "linux") { 128 } else { 16 };

// Suppress SIGPIPE per operation: native executables may retain the default
// signal disposition, and a disconnected peer must be an ordinary send error.
#[cfg(unix)]
fn send_vectored(socket: &mut TcpStream, buffers: &[io::IoSlice<'_>]) -> io::Result<usize> {
    use std::os::fd::AsRawFd;

    debug_assert!(buffers.len() <= GATHER_BATCH);
    let message = libc::msghdr {
        msg_name: std::ptr::null_mut(),
        msg_namelen: 0,
        msg_iov: buffers.as_ptr().cast_mut().cast(),
        msg_iovlen: buffers.len() as _,
        msg_control: std::ptr::null_mut(),
        msg_controllen: 0,
        msg_flags: 0,
    };
    socket.try_io(|| {
        // SAFETY: IoSlice is ABI-compatible with iovec on Unix. The kernel only
        // reads the vector and its buffers during this nonblocking call; their
        // owners and the locked socket remain live. The bounded batch fits the
        // platform's iovec count. No address or ancillary data is supplied.
        let result = unsafe { libc::sendmsg(socket.as_raw_fd(), &message, libc::MSG_NOSIGNAL) };
        if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result as usize) }
    })
}

#[cfg(not(unix))]
fn send_vectored(socket: &mut TcpStream, buffers: &[io::IoSlice<'_>]) -> io::Result<usize> {
    socket.write_vectored(buffers)
}

// The list remains borrowed for the whole call. Each boxed cell has a Bytes head
// and List tail; no intermediate vector grows with the number of chunks.
unsafe fn byte_chunk<'a>(cell: Value) -> (&'a [u8], Value) {
    // SAFETY: callers traverse a live List Bytes retained by the operation. The
    // returned slice is used only before that owner is released.
    unsafe {
        let object = crate::as_obj(cell);
        let offset = crate::data_offset(object);
        let head = crate::read_i64(object, offset);
        (crate::bytes_bytes(head), crate::read_i64(object, offset + 8))
    }
}

fn send_many_chunks(
    chunks: Value,
    write: impl FnMut(&[io::IoSlice<'_>]) -> io::Result<usize>,
) -> Result<(), String> {
    // A short list needs only a few iovecs on the suspended task's stack.
    // Count at most four cons cells, including any empty payloads, before
    // entering the frame for the normal platform limit.
    let mut cursor = chunks;
    for _ in 0..4 {
        if !crate::is_boxed(cursor) {
            break;
        }
        // SAFETY: chunks remains live until the send returns.
        cursor = unsafe { byte_chunk(cursor) }.1;
    }
    if crate::is_boxed(cursor) {
        send_groups::<GATHER_BATCH>(chunks, write)
    } else {
        send_groups::<4>(chunks, write)
    }
}

#[inline(never)]
fn send_groups<const LIMIT: usize>(
    chunks: Value,
    mut write: impl FnMut(&[io::IoSlice<'_>]) -> io::Result<usize>,
) -> Result<(), String> {
    let mut cursor = chunks;
    let mut batch = [MaybeUninit::uninit(); LIMIT];
    while crate::is_boxed(cursor) {
        let mut used = 0;
        while crate::is_boxed(cursor) && used < batch.len() {
            // SAFETY: chunks owns this cons cell and its Bytes head until return.
            let (bytes, tail) = unsafe { byte_chunk(cursor) };
            if !bytes.is_empty() {
                batch[used].write(io::IoSlice::new(bytes));
                used += 1;
            }
            cursor = tail;
        }
        // SAFETY: every slot below `used` was initialized in this iteration.
        // The original list owns all buffers across partial writes and parks.
        let mut pending = unsafe { batch[..used].assume_init_mut() };
        while !pending.is_empty() {
            if scheduler::is_cancelled() {
                return Err(scheduler::CANCELLED_MESSAGE.to_owned());
            }
            match write(pending) {
                Ok(0) => return Err("send: connection closed".to_owned()),
                Ok(count) => io::IoSlice::advance_slices(&mut pending, count),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
    }
    Ok(())
}

/// `Net.recv`: read up to `max` bytes from a connection (parking until data is
/// available). Returns `Result Bytes String`; an empty buffer signals end of
/// stream (the peer closed). Consumes the connection reference; `max` is an `Int`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_net_recv(conn: Value, max: Value) -> Value {
    let cap = crate::unbox_int(max).max(0) as usize;
    let result = {
        let obj = net_of(conn);
        match &**obj {
            NetObject::Conn { sock, src } => {
                let result = recv_value(sock, src, cap);
                #[cfg(target_os = "linux")]
                if result.is_ok() && cap != 0 {
                    small_writes::received(src.token);
                }
                result
            }
            NetObject::Listener { .. } | NetObject::Udp { .. } => {
                Err("recv: handle is not a connection".to_owned())
            }
        }
    };
    crate::fai_drop(conn);
    crate::fai_drop(max);
    match result {
        Ok(bytes) => ok_result(bytes),
        Err(e) => err_result(&e),
    }
}

fn recv_value(
    sock: &Mutex<TcpStream>,
    src: &Arc<IoSource>,
    capacity: usize,
) -> Result<Value, String> {
    // Let a busy worker serve other connections while this peer responds.
    // No buffer, socket lock or waiter registration spans the handoff.
    if capacity != 0 {
        scheduler::before_tcp_read(src.token);
    }
    if capacity <= 256 {
        recv_stack::<256>(sock, src, capacity)
    } else if capacity <= 4096 {
        #[cfg(unix)]
        {
            receive_ready(src, || receive_short(sock, src, capacity))
        }
        #[cfg(not(unix))]
        {
            recv_stack::<4096>(sock, src, capacity)
        }
    } else {
        #[cfg(unix)]
        if capacity == crate::receive_cache::CAPACITY {
            // Check out a cached window for one probe. On WouldBlock the
            // guard returns it before parking; a retry can run on any worker.
            let (buffer, count) = receive_ready(src, || {
                let mut buffer = ReceiveBuffer::new(capacity);
                let count = receive_once(sock, src, buffer.storage())?;
                Ok((buffer, count))
            })?;
            // SAFETY: only a successful recv transfers its initialized
            // prefix and the buffer it wrote into out of the probe.
            return Ok(unsafe { buffer.finish(count) });
        }
        let mut buffer = ReceiveBuffer::new(capacity);
        let count = recv_into(sock, src, buffer.storage())?.len();
        // SAFETY: the socket initialized exactly this prefix of the private buffer.
        Ok(unsafe { buffer.finish(count) })
    }
}

// Keep the bounded frame on the small-read path. The coroutine owns this stack
// across suspension, and only an independent Bytes copy leaves the function.
#[inline(never)]
fn recv_stack<const N: usize>(
    sock: &Mutex<TcpStream>,
    src: &Arc<IoSource>,
    capacity: usize,
) -> Result<Value, String> {
    debug_assert!(capacity <= N);
    let mut buffer = [MaybeUninit::uninit(); N];
    Ok(crate::make_bytes(recv_into(sock, src, &mut buffer[..capacity])?))
}

#[cfg(test)]
fn recv_loop(sock: &Mutex<TcpStream>, src: &Arc<IoSource>, cap: usize) -> Result<Vec<u8>, String> {
    let mut buffer = vec![MaybeUninit::uninit(); cap];
    Ok(recv_into(sock, src, &mut buffer)?.to_vec())
}

struct ReceiveBuffer {
    value: Value,
    capacity: usize,
}

impl ReceiveBuffer {
    fn new(capacity: usize) -> Self {
        let size = crate::checked_buffer_size(crate::STRING_BYTES_OFFSET, capacity, 1)
            .unwrap_or_else(|| crate::fai_allocation_size_panic());
        let pointer = if capacity == crate::receive_cache::CAPACITY {
            crate::receive_cache::allocate()
        } else {
            crate::alloc_obj(size, &crate::FAI_BYTES_DESC)
        };
        // SAFETY: the allocation has a length slot. No payload bytes are
        // visible until a successful receive, including after cache reuse.
        unsafe { crate::write_u64(pointer, crate::STRING_LEN_OFFSET, 0) };
        Self { value: crate::from_obj(pointer), capacity }
    }

    fn storage(&mut self) -> &mut [MaybeUninit<u8>] {
        // SAFETY: this guard owns the entire writable allocation exclusively.
        unsafe {
            std::slice::from_raw_parts_mut(
                crate::as_obj(self.value).add(crate::STRING_BYTES_OFFSET).cast(),
                self.capacity,
            )
        }
    }

    #[cfg(test)]
    fn filled(mut self, length: usize, byte: u8) -> Value {
        self.storage()[..length].fill(MaybeUninit::new(byte));
        // SAFETY: the entire requested prefix was just initialized.
        unsafe { self.finish(length) }
    }

    /// # Safety
    /// The first `length` bytes of the allocation must have been initialized.
    unsafe fn finish(mut self, length: usize) -> Value {
        debug_assert!(length <= self.capacity);
        if length < self.capacity / 4 {
            // A tiny read must not pin a mostly unused large allocation.
            // SAFETY: the caller guarantees this prefix was initialized.
            return crate::make_bytes(unsafe { self.storage()[..length].assume_init_ref() });
        }
        // SAFETY: the caller initialized this prefix; only that prefix is exposed.
        unsafe {
            crate::write_u64(crate::as_obj(self.value), crate::STRING_LEN_OFFSET, length as u64)
        };
        std::mem::replace(&mut self.value, crate::FAI_UNIT)
    }
}

impl Drop for ReceiveBuffer {
    fn drop(&mut self) {
        crate::fai_drop(self.value);
    }
}

#[cfg(unix)]
fn receive_once(
    sock: &Mutex<TcpStream>,
    src: &Arc<IoSource>,
    buffer: &mut [MaybeUninit<u8>],
) -> io::Result<usize> {
    use std::os::fd::AsRawFd;
    tcp_probe(sock, src, WATCH_READ, |socket| {
        socket.try_io(|| {
            // SAFETY: recv only writes to the supplied storage, which stays
            // live for this syscall. With flags zero on a TCP stream the
            // returned byte count is the initialized prefix, including EOF.
            let n = unsafe {
                libc::recv(socket.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len(), 0)
            };
            if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
        })
    })
}

// Keep the window on the worker for one nonblocking probe only. Both
// success and failure end the borrow before the caller can park. A task
// resumed elsewhere must reacquire the current worker's window.
#[cfg(unix)]
#[inline(never)]
fn receive_short(
    sock: &Mutex<TcpStream>,
    src: &Arc<IoSource>,
    capacity: usize,
) -> io::Result<Value> {
    thread_local! {
        static WINDOW: std::cell::RefCell<Box<[MaybeUninit<u8>]>> =
            std::cell::RefCell::new(Box::<[u8]>::new_uninit_slice(4096));
    }
    WINDOW.with_borrow_mut(|window| {
        let count = receive_once(sock, src, &mut window[..capacity])?;
        // SAFETY: recv initialized this prefix on success. Only an
        // independent Bytes value leaves the worker's scratch space.
        Ok(crate::make_bytes(unsafe { window[..count].assume_init_ref() }))
    })
}

/// Borrow only the prefix filled by a successful receive. Failed probes and
/// suspensions never lend uninitialized memory to a Rust `Read` implementation.
fn recv_into<'a>(
    sock: &Mutex<TcpStream>,
    src: &Arc<IoSource>,
    buffer: &'a mut [MaybeUninit<u8>],
) -> Result<&'a [u8], String> {
    #[cfg(unix)]
    let receive = || receive_once(sock, src, buffer);
    #[cfg(not(unix))]
    let receive = {
        use std::io::Read;
        buffer.fill(MaybeUninit::new(0));
        // SAFETY: the complete requested window is initialized for Read.
        let initialized = unsafe { buffer.assume_init_mut() };
        move || sock.lock().expect("connection lock").read(initialized)
    };
    let n = receive_ready(src, receive)?;
    // SAFETY: a successful probe initialized at least the first n
    // bytes. The remainder stays private, even on a short read.
    Ok(unsafe { buffer[..n].assume_init_ref() })
}

fn receive_ready<T>(
    src: &IoSource,
    mut receive: impl FnMut() -> io::Result<T>,
) -> Result<T, String> {
    loop {
        if scheduler::is_cancelled() {
            return Err(scheduler::CANCELLED_MESSAGE.to_owned());
        }
        let res = try_io(&src.read, &mut receive);
        match res {
            Ok(value) => return Ok(value),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// `Net.close`: shut down a connection (a no-op extra on a listener) and release
/// this reference. The socket's fd closes once the last reference is dropped (its
/// `Drop` deregisters from the reactor). Returns `Unit`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_net_close(handle: Value) -> Value {
    {
        let obj = net_of(handle);
        if let NetObject::Conn { sock, src } = &**obj {
            close_connection(sock, src);
        }
    }
    crate::fai_drop(handle);
    crate::FAI_UNIT
}

fn close_connection(sock: &Mutex<TcpStream>, src: &Arc<IoSource>) {
    if let Ok(s) = sock.lock() {
        let _ = s.shutdown(Shutdown::Both);
    }
    // A local shutdown may not produce another OS edge on every platform.
    // Every parked operation must retry and observe its terminal socket result.
    wake_direction(&src.read);
    wake_direction(&src.write);
}

// ---------------------------------------------------------------------------
// UDP sockets.
// ---------------------------------------------------------------------------
//
// A `UdpSocket` Fai value is a `KIND_NET` handle like the TCP ones. UDP is
// connectionless: `udpSend` addresses each datagram (`host`/`port`) and `udpRecv`
// reports the sender, so there is no accept/connect. Datagrams are whole messages:
// `udpRecv` returns one datagram (truncated to the buffer) per call.

/// `Net.udpBind`: bind a UDP socket to `0.0.0.0:port` (port `0` picks a free one).
/// Returns `Result UdpSocket String`. The port is a checked uniform `Int`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_udp_bind(port: Value) -> Value {
    let p = match take_port(port) {
        Ok(port) => port,
        Err(error) => return err_result(error),
    };
    let addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, p));
    match UdpSocket::bind(addr) {
        Ok(mut sock) => match register(&mut sock) {
            Ok(src) => ok_result(net_handle_value(NetObject::Udp { sock: Mutex::new(sock), src })),
            Err(e) => err_result(&e.to_string()),
        },
        Err(e) => err_result(&e.to_string()),
    }
}

/// `Net.udpLocalPort`: the port a UDP socket is bound to (`0` if unavailable).
/// Consumes the socket reference.
#[unsafe(no_mangle)]
pub extern "C" fn fai_udp_local_port(sock: Value) -> Value {
    let port = {
        let obj = net_of(sock);
        match &**obj {
            NetObject::Udp { sock, .. } => {
                sock.lock().expect("udp lock").local_addr().map_or(0, |a| a.port())
            }
            NetObject::Listener { .. } | NetObject::Conn { .. } => 0,
        }
    };
    crate::fai_drop(sock);
    crate::fai_box_int(i64::from(port))
}

/// `Net.udpSend`: send `bytes` as one datagram to `host:port` (resolving a hostname
/// on the blocking pool). Returns `Result Unit String`. Consumes `sock` and
/// `bytes`; `host` is a boxed `String` and `port` a checked uniform `Int`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_udp_send(sock: Value, host: Value, port: Value, bytes: Value) -> Value {
    // SAFETY: `host` is a boxed `String`.
    let h = unsafe { crate::string_str(host) }.to_owned();
    crate::fai_drop(host);
    let p = match take_port(port) {
        Ok(port) => port,
        Err(error) => {
            crate::fai_drop(sock);
            crate::fai_drop(bytes);
            return err_result(error);
        }
    };
    let dest = match resolve_addr(h, p) {
        Ok(a) => a,
        Err(e) => {
            crate::fai_drop(sock);
            crate::fai_drop(bytes);
            return err_result(&e);
        }
    };
    let result = {
        let obj = net_of(sock);
        match &**obj {
            NetObject::Udp { sock, src } => {
                // SAFETY: `bytes` is a boxed `Bytes`, valid until dropped below.
                let data = unsafe { crate::bytes_bytes(bytes) };
                udp_send_loop(sock, src, data, dest)
            }
            NetObject::Listener { .. } | NetObject::Conn { .. } => {
                Err("udpSend: handle is not a UDP socket".to_owned())
            }
        }
    };
    crate::fai_drop(sock);
    crate::fai_drop(bytes);
    match result {
        Ok(()) => send_success(),
        Err(e) => err_result(&e),
    }
}

fn udp_send_loop(
    sock: &Mutex<UdpSocket>,
    src: &Arc<IoSource>,
    data: &[u8],
    dest: SocketAddr,
) -> Result<(), String> {
    loop {
        if scheduler::is_cancelled() {
            return Err(scheduler::CANCELLED_MESSAGE.to_owned());
        }
        let res = try_io(&src.write, || sock.lock().expect("udp lock").send_to(data, dest));
        match res {
            // A datagram is sent whole; a short count should not happen for UDP.
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// `Net.udpRecv`: receive one datagram (up to `max` bytes; a longer datagram is
/// truncated), parking until one arrives. Returns `Result (Bytes * String * Int)
/// String` — the payload and the sender's host and port. Consumes the socket
/// reference; `max` is an `Int`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_udp_recv(sock: Value, max: Value) -> Value {
    let cap = crate::unbox_int(max).max(0) as usize;
    let result = {
        let obj = net_of(sock);
        match &**obj {
            NetObject::Udp { sock, src } => udp_recv_loop(sock, src, cap),
            NetObject::Listener { .. } | NetObject::Conn { .. } => {
                Err("udpRecv: handle is not a UDP socket".to_owned())
            }
        }
    };
    crate::fai_drop(sock);
    crate::fai_drop(max);
    match result {
        Ok((buf, from)) => {
            let data = crate::make_bytes(&buf);
            let host = crate::make_string(from.ip().to_string().as_bytes());
            let port = crate::fai_box_int(i64::from(from.port()));
            ok_result(crate::compact_value::<0, 3>([data, host, port]))
        }
        Err(e) => err_result(&e),
    }
}

fn udp_recv_loop(
    sock: &Mutex<UdpSocket>,
    src: &Arc<IoSource>,
    cap: usize,
) -> Result<(Vec<u8>, SocketAddr), String> {
    let mut buf = vec![0u8; cap];
    loop {
        if scheduler::is_cancelled() {
            return Err(scheduler::CANCELLED_MESSAGE.to_owned());
        }
        let res = try_io(&src.read, || sock.lock().expect("udp lock").recv_from(&mut buf));
        match res {
            Ok((n, from)) => {
                buf.truncate(n);
                return Ok((buf, from));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// `Net.udpClose`: release this UDP socket reference (the fd closes once the last
/// reference is dropped). Returns `Unit`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_udp_close(sock: Value) -> Value {
    crate::fai_drop(sock);
    crate::FAI_UNIT
}

#[cfg(test)]
#[path = "connect_tests.rs"]
mod connect_tests;

#[cfg(all(test, unix))]
#[path = "send_signal_tests.rs"]
mod send_signal_tests;

#[cfg(test)]
mod receive_tests;

#[cfg(test)]
mod listener_tests;

#[cfg(all(target_os = "linux", test))]
mod subscription_tests;

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use mio::net::TcpStream;

    use super::*;
    use crate::scheduler::block_on;

    #[test]
    fn an_inline_send_returns_an_ordinary_success_cell() {
        let _guard = crate::tests::lock();
        let before = (crate::live_count(), crate::live_bytes());
        let success = send_success();
        assert_ne!(success, permanent_success());
        assert_eq!(crate::fai_equal_borrowed(success, permanent_success()), crate::from_bool(true));
        assert_eq!(crate::values_hash(success), crate::values_hash(permanent_success()));
        crate::fai_drop(success);
        assert_eq!((crate::live_count(), crate::live_bytes()), before);
    }

    #[test]
    fn sharing_and_resetting_a_success_never_recycles_the_static_cell() {
        let _guard = crate::tests::lock();
        let before = crate::allocations();
        let value = crate::fai_mark_shared(permanent_success());
        let reference = crate::fai_dup(value);
        assert_eq!(crate::fai_drop_reuse(reference), crate::NO_REUSE);
        assert_eq!(crate::fai_data_field(value, 0), crate::FAI_UNIT);
        // SAFETY: the sole uniform field has been loaded and is immediate.
        assert_eq!(unsafe { crate::fai_reset_fields(value) }, crate::NO_REUSE);
        assert_eq!(crate::data_tag_of(permanent_success()), 0);
        assert_eq!(crate::allocations(), before);
    }

    #[test]
    fn simultaneous_send_success_readers_preserve_the_shared_header() {
        let _guard = crate::tests::lock();
        let first = permanent_success();
        let other = std::thread::spawn(move || {
            let second = permanent_success();
            assert_eq!(second, first);
            assert_eq!(crate::fai_data_field(second, 0), crate::FAI_UNIT);
            crate::fai_drop(second);
        });
        crate::fai_drop(crate::fai_dup(first));
        other.join().unwrap();
        // SAFETY: the static object always retains its original header.
        assert_eq!(unsafe { crate::rc_load(crate::as_obj(first)) }, crate::IMMORTAL_RC);
    }

    #[test]
    fn socket_vectored_send_preserves_order_and_empty_slices() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let sender = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        sender.set_nonblocking(true).unwrap();
        let mut sender = TcpStream::from_std(sender);
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let buffers = [io::IoSlice::new(b"ab"), io::IoSlice::new(b""), io::IoSlice::new(b"cdef")];
        assert_eq!(send_vectored(&mut sender, &buffers).unwrap(), 6);
        let mut received = [0; 6];
        peer.read_exact(&mut received).unwrap();
        assert_eq!(&received, b"abcdef");
    }

    #[test]
    fn gather_write_handles_partial_progress_and_empty_chunks() {
        let _guard = crate::tests::lock();
        let base = (crate::live_count(), crate::live_bytes());
        let chunks = crate::cons_list(&[
            crate::make_bytes(b"ab"),
            crate::make_bytes(b""),
            crate::make_bytes(b"cdef"),
            crate::make_bytes(b"ghi"),
        ]);
        let mut output = Vec::new();
        send_many_chunks(chunks, |batch| {
            let part: Vec<u8> =
                batch.iter().flat_map(|bytes| bytes.iter().copied()).take(3).collect();
            output.extend_from_slice(&part);
            Ok(part.len())
        })
        .unwrap();
        assert_eq!(output, b"abcdefghi");
        crate::fai_drop(chunks);
        assert_eq!((crate::live_count(), crate::live_bytes()), base);
    }

    #[test]
    fn a_fifth_chunk_still_shares_the_first_write() {
        let _guard = crate::tests::lock();
        let chunks = crate::cons_list(&[
            crate::make_bytes(b"a"),
            crate::make_bytes(b"bb"),
            crate::make_bytes(b"ccc"),
            crate::make_bytes(b"dd"),
            crate::make_bytes(b"e"),
        ]);
        let mut calls = 0;
        send_many_chunks(chunks, |batch| {
            calls += 1;
            assert_eq!(batch.len(), 5);
            let sent: Vec<_> = batch.iter().flat_map(|s| s.iter().copied()).collect();
            assert_eq!(sent, b"abbcccdde");
            Ok(sent.len())
        })
        .unwrap();
        crate::fai_drop(chunks);
        assert_eq!(calls, 1);
    }

    #[test]
    fn gather_write_bounds_each_vector_batch() {
        let _guard = crate::tests::lock();
        let values: Vec<_> = (0u8..193).map(|byte| crate::make_bytes(&[byte])).collect();
        let chunks = crate::cons_list(&values);
        let mut output = Vec::new();
        let mut batches = Vec::new();
        send_many_chunks(chunks, |batch| {
            batches.push(batch.len());
            let part: Vec<u8> = batch.iter().flat_map(|bytes| bytes.iter().copied()).collect();
            output.extend_from_slice(&part);
            Ok(part.len())
        })
        .unwrap();
        if cfg!(target_os = "linux") {
            assert_eq!(batches, [128, 65]);
        } else {
            assert_eq!(batches, [16; 12].into_iter().chain([1]).collect::<Vec<_>>());
        }
        assert_eq!(output, (0u8..193).collect::<Vec<_>>());
        crate::fai_drop(chunks);
    }

    #[test]
    fn gather_write_resumes_inside_a_chunk_across_batches_and_retries() {
        let _guard = crate::tests::lock();
        let values: Vec<_> =
            (0u8..193).flat_map(|i| [crate::make_bytes(&[i, i]), crate::make_bytes(&[])]).collect();
        let chunks = crate::cons_list(&values);
        let mut output = Vec::new();
        let mut calls = 0;
        send_many_chunks(chunks, |batch| {
            calls += 1;
            if calls == 2 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let start = output.len();
            output.extend(batch.iter().flat_map(|s| s.iter().copied()).take(31));
            Ok(output.len() - start)
        })
        .unwrap();
        assert_eq!(output, (0u8..193).flat_map(|i| [i, i]).collect::<Vec<_>>());
        crate::fai_drop(chunks);
    }

    #[test]
    fn gather_write_finishes_a_partial_batch_before_loading_the_next() {
        let _guard = crate::tests::lock();
        let base = (crate::live_count(), crate::live_bytes());
        let mut values: Vec<_> = (0..GATHER_BATCH).map(|_| crate::make_bytes(b"ab")).collect();
        values.extend([crate::make_bytes(b""), crate::make_bytes(b"next")]);
        let chunks = crate::cons_list(&values);
        let mut calls = 0;
        send_many_chunks(chunks, |batch| {
            calls += 1;
            match calls {
                1 => {
                    assert_eq!(batch.len(), GATHER_BATCH);
                    Ok(GATHER_BATCH * 2 - 1)
                }
                2 => {
                    assert_eq!(batch.len(), 1);
                    assert_eq!(&*batch[0], b"b");
                    Err(io::ErrorKind::Interrupted.into())
                }
                3 => {
                    assert_eq!(batch.len(), 1);
                    assert_eq!(&*batch[0], b"b");
                    Ok(1)
                }
                4 => {
                    assert_eq!(batch.len(), 1);
                    assert_eq!(&*batch[0], b"next");
                    Ok(4)
                }
                _ => panic!("unexpected additional write"),
            }
        })
        .unwrap();
        assert_eq!(calls, 4);
        crate::fai_drop(chunks);
        assert_eq!((crate::live_count(), crate::live_bytes()), base);
    }

    #[test]
    fn gather_write_error_after_partial_progress_leaves_the_list_intact() {
        let _guard = crate::tests::lock();
        let base = (crate::live_count(), crate::live_bytes());
        let chunks = crate::cons_list(&[crate::make_bytes(b"abc"), crate::make_bytes(b"d")]);
        let mut accepted = false;
        let result = send_many_chunks(chunks, |batch| {
            if accepted {
                assert_eq!(&*batch[0], b"bc");
                Err(io::Error::other("failed"))
            } else {
                accepted = true;
                Ok(1)
            }
        });
        assert_eq!(result, Err("failed".into()));
        send_many_chunks(chunks, |batch| {
            assert_eq!(batch.len(), 2);
            assert_eq!(&*batch[0], b"abc");
            assert_eq!(&*batch[1], b"d");
            Ok(4)
        })
        .unwrap();
        crate::fai_drop(chunks);
        assert_eq!((crate::live_count(), crate::live_bytes()), base);
    }

    #[test]
    fn gather_write_retries_interrupted_calls() {
        let _guard = crate::tests::lock();
        let chunks = crate::cons_list(&[crate::make_bytes(b"retry")]);
        let mut interrupted = false;
        send_many_chunks(chunks, |batch| {
            if !interrupted {
                interrupted = true;
                Err(io::ErrorKind::Interrupted.into())
            } else {
                assert_eq!(&*batch[0], b"retry");
                Ok(5)
            }
        })
        .unwrap();
        crate::fai_drop(chunks);
    }

    #[test]
    fn gather_write_rejects_zero_progress() {
        let _guard = crate::tests::lock();
        let chunks = crate::cons_list(&[crate::make_bytes(b"pending")]);
        assert_eq!(send_many_chunks(chunks, |_| Ok(0)), Err("send: connection closed".into()));
        crate::fai_drop(chunks);
    }

    #[test]
    fn empty_gather_write_does_not_call_the_writer() {
        let _guard = crate::tests::lock();
        let chunks = crate::cons_list(&[crate::make_bytes(b"")]);
        assert_eq!(send_many_chunks(chunks, |_| panic!("empty write")), Ok(()));
        crate::fai_drop(chunks);
    }

    mod proptests {
        use proptest::prelude::*;

        use super::{GATHER_BATCH, TimerQueues, scheduler, send_many_chunks};

        proptest! {
            #[test]
            fn worker_timers_match_one_ordered_set(
                lanes in 1usize..=32,
                events in prop::collection::vec((0u8..6, any::<u8>(), 0u8..16), 1..160),
            ) {
                use std::collections::BTreeSet;
                use std::time::{Duration, Instant};
                let now = Instant::now();
                let queues = TimerQueues::new(lanes);
                let mut held = Vec::new();
                let mut expected = BTreeSet::new();
                for (action, index, tick) in events {
                    let deadline = now + Duration::from_nanos(u64::from(tick));
                    let position = usize::from(index);
                    if action < 3 {
                        let waiter = scheduler::idle_waiter();
                        let (guard, wake) = if lanes == 1 {
                            queues.register(deadline, waiter)
                        } else {
                            queues.register_at(position % lanes, deadline, waiter)
                        };
                        prop_assert_eq!(wake, expected.first().is_none_or(|&(t, _)| t > deadline));
                        expected.insert((deadline, held.len()));
                        held.push(Some(guard));
                    } else if action == 3 && !held.is_empty() {
                        let id = position % held.len();
                        if let Some(guard) = held[id].take() {
                            prop_assert_eq!(guard.task.timer_waiting(), expected.remove(&(guard.key.0, id)));
                        }
                    } else {
                        let mut ready = Vec::new();
                        queues.expire(deadline, &mut ready);
                        for task in ready {
                            let (t, id) = expected.pop_first().expect("unexpected timer");
                            prop_assert!(t <= deadline);
                            prop_assert!(task.same_task(&held[id].as_ref().unwrap().task));
                            prop_assert!(!task.timer_waiting());
                        }
                        prop_assert!(expected.first().is_none_or(|&(t, _)| t > deadline));
                    }
                    prop_assert_eq!(queues.first(), expected.first().map(|&(t, _)| t));
                }
                drop(held);
                prop_assert_eq!(queues.first(), None);
                prop_assert!(queues.earliest.lock().unwrap().is_empty());
            }

            #[test]
            fn gather_write_preserves_bytes_under_arbitrary_short_writes(
                chunks in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..9), 0..160),
                limits in prop::collection::vec(1usize..64, 1..16),
            ) {
                let _guard = crate::tests::lock();
                let base = (crate::live_count(), crate::live_bytes());
                let parts = chunks.iter().map(|p| crate::make_bytes(p)).collect::<Vec<_>>();
                let list = crate::cons_list(&parts);
                let mut output = Vec::new();
                let mut calls = 0;
                let result = send_many_chunks(list, |batch| {
                    assert!((1..=GATHER_BATCH).contains(&batch.len()));
                    assert!(batch.iter().all(|part| !part.is_empty()));
                    let limit = limits[calls % limits.len()];
                    calls += 1;
                    let previous = output.len();
                    output.extend(batch.iter().flat_map(|s| s.iter().copied()).take(limit));
                    Ok(output.len() - previous)
                });
                crate::fai_drop(list);
                prop_assert_eq!(result, Ok(()));
                prop_assert_eq!(output, chunks.concat());
                prop_assert_eq!((crate::live_count(), crate::live_bytes()), base);
            }
        }
    }

    #[test]
    fn full_receive_buffer_transfers_its_allocation() {
        let _guard = crate::tests::lock();
        let base = (crate::live_count(), crate::live_bytes());
        crate::reset_allocations();
        let buffer = ReceiveBuffer::new(65536);
        let original = buffer.value;
        let result = buffer.filled(65536, 255);
        assert_eq!(result, original);
        assert_eq!(crate::allocations(), 1);
        // SAFETY: the finished buffer owns its initialized visible payload.
        assert!(unsafe { crate::bytes_bytes(result) }.iter().all(|&byte| byte == 255));
        crate::fai_drop(result);
        assert_eq!((crate::live_count(), crate::live_bytes()), base);
    }

    #[test]
    fn short_receive_does_not_retain_large_storage() {
        let _guard = crate::tests::lock();
        let base = (crate::live_count(), crate::live_bytes());
        let result = ReceiveBuffer::new(65536).filled(1, 42);
        assert!(crate::live_bytes() - base.1 < 128);
        // SAFETY: finish published exactly one initialized byte.
        assert_eq!(unsafe { crate::bytes_bytes(result) }, [42]);
        crate::fai_drop(result);
        assert_eq!((crate::live_count(), crate::live_bytes()), base);
    }

    #[test]
    fn failed_receive_releases_its_private_buffer() {
        let _guard = crate::tests::lock();
        let base = (crate::live_count(), crate::live_bytes());
        drop(ReceiveBuffer::new(65536));
        assert_eq!((crate::live_count(), crate::live_bytes()), base);
    }

    #[track_caller]
    fn run_worker_driver_case(case: &str) {
        run_driver(case, 1);
    }

    #[track_caller]
    pub(super) fn run_driver(case: &str, workers: usize) {
        use wait_timeout::ChildExt;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "reactor::tests::worker_driver_child", "--nocapture"])
            .env("FAI_WORKERS", workers.to_string())
            .env("FAI_WORKER_DRIVER_CASE", case)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let status = child.wait_timeout(Duration::from_secs(20)).unwrap();
        if status.is_none() {
            child.kill().unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(status.is_some() && output.status.success(), "{case}: {output:?}");
    }

    #[test]
    fn sole_worker_drives_network_readiness() {
        run_worker_driver_case("network");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn handoffs_serve_an_occupied_peers_queue_before_any_reader_starts() {
        run_driver("shared-occupied", 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn worker_pool_drives_readiness() {
        run_driver("network", 4);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_reactor_started_before_the_pool_keeps_its_own_poller() {
        run_driver("outside-pool", 4);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn worker_pool_drives_timer_deadlines() {
        run_driver("timer", 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_runnable_pool_worker_services_deadlines_while_its_peer_is_busy() {
        run_driver("polling-timer", 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn worker_pool_cancels_sleep_while_polling() {
        run_driver("cancel", 4);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn external_batch_can_wake_every_worker_including_the_poller() {
        run_driver("polling-batch", 4);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn separate_readiness_edges_can_resume_every_idle_worker() {
        run_driver("shared-sockets", 4);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_forwarded_deadline_interrupts_an_unbounded_wait() {
        run_driver("shared-deadline", 4);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn successive_batches_can_use_every_worker_in_the_shared_pool() {
        run_driver("shared-batches", 8);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_large_idle_pool_keeps_two_blocking_pollers() {
        run_driver("shared-limit", 8);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn new_socket_edges_reach_replacements_for_occupied_pollers() {
        run_driver("shared-replacement", 8);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_first_task_of_a_pair_can_block_waiting_for_the_second() {
        run_driver("shared-pair", 8);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn installing_the_selector_releases_preexisting_condition_waiters() {
        run_driver("shared-start", 4);
    }

    #[cfg(target_os = "linux")]
    fn settled_pool() -> usize {
        assert!(shared_waits());
        loop {
            if let Some(count) = scheduler::settled_pollers()
                && count >= 2
            {
                return count;
            }
            std::thread::yield_now();
        }
    }

    #[cfg(target_os = "linux")]
    fn shared_sockets(count: u8) {
        // Each handler holds its worker until all the other sockets
        // have made progress. No other work is submitted between writes.
        let gate = Arc::new(std::sync::Barrier::new(usize::from(count) + 1));
        let (sent, received) = std::sync::mpsc::channel();
        let mut peers = Vec::new();
        let mut tasks = Vec::new();
        for byte in 1..=count {
            let (mut socket, peer) = connected_pair();
            let source = register(&mut socket).unwrap();
            let observer = Arc::clone(&source);
            let barrier = Arc::clone(&gate);
            let worker = sent.clone();
            tasks.push(scheduler::spawn(Box::new(move || {
                let mut buffer = [0];
                assert_eq!(receive_ready(&source, || socket.read(&mut buffer)).unwrap(), 1);
                deregister(&source, &mut socket);
                worker.send(buffer[0]).unwrap();
                barrier.wait();
                imm(1)
            })));
            wait_for_registrations(&observer.read, 1);
            peers.push((peer, byte));
        }
        assert_eq!(settled_pool(), 2);
        for (mut peer, byte) in peers {
            peer.write_all(&[byte]).unwrap();
            assert_eq!(received.recv_timeout(Duration::from_secs(5)).unwrap(), byte);
        }
        gate.wait();
        block_on(Box::new(move || {
            for t in tasks {
                assert_eq!(scheduler::await_handle(&t), imm(1));
            }
            imm(0)
        }));
    }

    #[cfg(target_os = "linux")]
    fn shared_deadline() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (sent, done) = std::sync::mpsc::channel();
        let child = scheduler::spawn(Box::new(move || {
            tx.send(scheduler::current_parked()).unwrap();
            scheduler::park();
            sent.send(Instant::now()).unwrap();
            imm(1)
        }));
        let parked = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(settled_pool(), 2);
        let deadline = Instant::now() + Duration::from_millis(2);
        let (_registration, first) = reactor().timers.register(deadline, parked);
        assert!(first);
        // Simulate a busy worker that saw the wake and must pass it on.
        handoff_timeout();
        assert!(done.recv_timeout(Duration::from_secs(5)).unwrap() >= deadline);
        let joined = block_on(Box::new(move || scheduler::await_handle(&child)));
        assert_eq!(joined, imm(1));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_worker_can_wake_its_only_peer_from_a_blocking_poll() {
        run_driver("polling-spawn", 2);
    }

    #[test]
    fn sole_worker_drives_timer_deadlines() {
        run_worker_driver_case("timer");
    }

    #[cfg(unix)]
    #[test]
    fn parked_receivers_release_the_worker_read_window() {
        run_driver("short-read-window", 1);
    }

    #[cfg(unix)]
    #[test]
    fn receivers_on_a_worker_pool_copy_only_their_own_input() {
        run_driver("short-read-window", 4);
    }

    #[cfg(unix)]
    #[test]
    fn parked_receivers_release_unfilled_cached_buffers() {
        run_driver("cached-read-window", 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_worker_pool_can_resume_reads_without_retaining_unfilled_buffers() {
        run_driver("cached-read-window", 4);
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_a_cached_read_leaves_the_next_receive_intact() {
        run_driver("cached-read-cancel", 4);
    }

    #[cfg(unix)]
    fn cancel_cached_read() {
        let (mut socket, mut peer) = connected_pair();
        let source = register(&mut socket).unwrap();
        let socket = Arc::new(Mutex::new(socket));
        let blocked = {
            let socket = Arc::clone(&socket);
            let source = Arc::clone(&source);
            scheduler::spawn(Box::new(move || {
                let err = recv_value(&socket, &source, crate::receive_cache::CAPACITY).unwrap_err();
                assert_eq!(err, scheduler::CANCELLED_MESSAGE);
                imm(1)
            }))
        };
        wait_for_registrations(&source.read, 1);
        scheduler::cancel_handle(&blocked);
        block_on(Box::new(move || {
            assert_eq!(scheduler::await_handle(&blocked), imm(1));
            assert_eq!(pending_waiters(&source.read), 0);
            peer.write_all(b"x").unwrap();
            peer.shutdown(Shutdown::Write).unwrap();
            let bytes = recv_value(&socket, &source, crate::receive_cache::CAPACITY).unwrap();
            let end = recv_value(&socket, &source, crate::receive_cache::CAPACITY).unwrap();
            // SAFETY: both receive results remain owned throughout the checks.
            unsafe {
                assert_eq!(crate::bytes_bytes(bytes), b"x");
                assert!(crate::bytes_bytes(end).is_empty());
            }
            crate::fai_drop(bytes);
            crate::fai_drop(end);
            deregister(&source, &mut *socket.lock().unwrap());
            imm(0)
        }));
    }

    #[cfg(unix)]
    fn simultaneous_reads(capacity: usize) {
        let baseline = (crate::live_count(), crate::live_bytes());
        let mut waiting = Vec::new();
        for id in 0u8..32 {
            let (mut socket, peer) = connected_pair();
            let source = register(&mut socket).unwrap();
            let watch = Arc::clone(&source);
            let receiver = scheduler::spawn(Box::new(move || {
                let mut socket = Mutex::new(socket);
                let value = recv_value(&socket, &source, capacity).unwrap();
                deregister(&source, socket.get_mut().unwrap());
                value
            }));
            waiting.push((id, peer, watch, receiver));
        }
        for (_, _, source, _) in &waiting {
            wait_for_registrations(&source.read, 1);
        }
        // No peer has supplied any bytes. All the failed probes have finished,
        // so the parked tasks should own no receive storage.
        assert_eq!((crate::live_count(), crate::live_bytes()), baseline);
        for (id, peer, _, _) in waiting.iter_mut().rev() {
            peer.write_all(&[*id]).unwrap();
        }
        let checked = block_on(Box::new(move || {
            for (id, _peer, _, receiver) in waiting {
                let bytes = scheduler::await_handle(&receiver);
                // SAFETY: the task returned one owned Bytes, still live here.
                assert_eq!(unsafe { crate::bytes_bytes(bytes) }, [id]);
                crate::fai_drop(bytes);
            }
            imm(1)
        }));
        assert_eq!(checked, imm(1));
    }

    #[test]
    fn external_work_wakes_a_polling_worker() {
        run_worker_driver_case("external");
    }

    #[test]
    fn work_queued_before_reactor_startup_prevents_the_first_blocking_poll() {
        run_worker_driver_case("startup");
    }

    #[test]
    fn external_cancellation_wakes_a_polling_worker() {
        run_worker_driver_case("cancel");
    }

    #[test]
    fn due_timer_progresses_while_a_task_keeps_itself_runnable() {
        run_worker_driver_case("busy-timer");
    }

    #[test]
    fn an_uninterrupted_tcp_exchange_cannot_starve_a_due_timer() {
        run_worker_driver_case("continuous-replies");
    }

    #[test]
    fn reading_buffered_tcp_input_also_services_a_due_timer() {
        run_worker_driver_case("continuous-input");
    }

    fn continuous_input(replies: bool) {
        let served = block_on(Box::new(move || {
            let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let observed = Arc::clone(&ready);
            let (tx, rx) = std::sync::mpsc::channel();
            let child = scheduler::spawn(Box::new(move || {
                tx.send(scheduler::current_parked()).unwrap();
                scheduler::park();
                observed.store(true, Ordering::Release);
                imm(1)
            }));
            // Give the sole worker to the child until it parks. Make its
            // timer due without posting any more runnable work.
            scheduler::note_tcp_write(9);
            scheduler::before_tcp_read(9);
            let waiter = rx.try_recv().unwrap();
            let (_registration, _) = reactor().timers.register(Instant::now(), waiter);
            if replies {
                for _ in 0..64 {
                    scheduler::note_tcp_write(9);
                    scheduler::before_tcp_read(9);
                }
            } else {
                let (mut socket, mut peer) = connected_pair();
                let source = register(&mut socket).unwrap();
                let mut socket = Mutex::new(socket);
                peer.write_all(&[7; 64]).unwrap();
                for _ in 0..64 {
                    let byte = recv_value(&socket, &source, 1).unwrap();
                    // SAFETY: the read returned an owned Bytes value.
                    assert_eq!(unsafe { crate::bytes_bytes(byte) }, b"\x07");
                    crate::fai_drop(byte);
                }
                deregister(&source, socket.get_mut().unwrap());
            }
            // Awaiting would let the worker poll even if the loop never did.
            let ran = ready.load(Ordering::Acquire);
            assert_eq!(scheduler::await_handle(&child), imm(1));
            imm(i64::from(ran))
        }));
        assert_eq!(served, imm(1), "due timer was not served");
    }

    #[test]
    fn a_busy_receiver_gives_runnable_work_a_turn() {
        run_worker_driver_case("busy-receiver");
    }

    #[test]
    fn a_vectored_write_also_allows_a_receive_handoff() {
        run_worker_driver_case("busy-gather");
    }

    #[test]
    fn a_receiver_without_a_peer_does_not_park() {
        run_worker_driver_case("lone-receiver");
    }

    #[test]
    fn a_read_on_a_different_connection_does_not_yield() {
        run_worker_driver_case("different-socket");
    }

    #[test]
    fn a_send_hint_does_not_carry_over_to_a_new_task() {
        run_worker_driver_case("next-turn");
    }

    #[test]
    fn cancellation_during_a_read_handoff_is_observed_before_the_probe() {
        run_worker_driver_case("cancel-handoff");
    }

    #[test]
    fn a_ready_batch_wakes_the_whole_idle_pool() {
        run_driver("batch", 4);
    }

    #[test]
    fn a_single_external_submission_wakes_a_fully_idle_pool() {
        run_driver("one", 4);
    }

    #[test]
    fn busy_workers_can_handoff_before_the_next_tcp_probe() {
        run_driver("pool-handoff", 2);
    }

    #[test]
    fn a_different_socket_never_hands_off_in_a_worker_pool() {
        run_driver("pool-other", 2);
    }

    #[test]
    fn repeated_tcp_handoffs_admit_pending_shared_work() {
        run_driver("pool-fair", 2);
    }

    // Hold both workers until the queue contains the readers followed by
    // one marker. Release just one worker: only a voluntary handoff can let
    // the marker run before a reader finishes.
    fn pool_handoffs(case: &str) {
        let (ready, started) = std::sync::mpsc::channel();
        let hold = || {
            let (release, wait) = std::sync::mpsc::channel();
            let ready = ready.clone();
            let task = scheduler::spawn(Box::new(move || {
                ready.send(()).unwrap();
                wait.recv().unwrap();
                imm(0)
            }));
            (release, task)
        };
        let (go, first) = hold();
        let (stop, other) = hold();
        started.recv().unwrap();
        started.recv().unwrap();

        let admitted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (report, reports) = std::sync::mpsc::channel();
        let read = if case == "pool-other" { 2 } else { 1 };
        let (readers, rounds) = if case == "pool-fair" { (96, 4) } else { (1, 1) };
        let mut tasks = vec![first, other];
        for _ in 0..readers {
            let shared = Arc::clone(&admitted);
            let completed = report.clone();
            tasks.push(scheduler::spawn(Box::new(move || {
                for _ in 0..rounds {
                    scheduler::note_tcp_write(1);
                    scheduler::before_tcp_read(read);
                }
                completed.send(shared.load(Ordering::Acquire)).unwrap();
                imm(0)
            })));
        }
        tasks.push(scheduler::spawn(Box::new(move || {
            admitted.store(true, Ordering::Release);
            imm(0)
        })));
        go.send(()).unwrap();
        drop(report);
        let results: Vec<_> = reports.into_iter().collect();
        stop.send(()).unwrap();
        block_on(Box::new(move || {
            for task in tasks {
                scheduler::await_handle(&task);
            }
            imm(0)
        }));
        assert_eq!(results, vec![case != "pool-other"; readers]);
    }

    fn idle_pool(count: usize) {
        let (send, recv) = std::sync::mpsc::channel();
        let (enter, arrivals) = std::sync::mpsc::channel();
        let barrier = Arc::new(std::sync::Barrier::new(count + 1));
        let handles: Vec<_> = (0..count)
            .map(|_| {
                let sender = send.clone();
                let entered = enter.clone();
                let started = Arc::clone(&barrier);
                scheduler::spawn(Box::new(move || {
                    sender.send(scheduler::current_parked()).unwrap();
                    scheduler::park();
                    // All selected tasks must resume on separate workers.
                    entered.send(()).unwrap();
                    started.wait();
                    imm(1)
                }))
            })
            .collect();
        let tasks: Vec<_> = (0..count).map(|_| recv.recv().unwrap()).collect();
        while !scheduler::all_workers_waiting() {
            std::thread::yield_now();
        }
        scheduler::unpark_many(tasks.into_iter());
        for _ in 0..count {
            arrivals.recv_timeout(Duration::from_secs(5)).expect("worker did not enter callback");
        }
        barrier.wait();
        let total = block_on(Box::new(move || {
            imm(handles.iter().map(|task| of_imm(scheduler::await_handle(task))).sum())
        }));
        assert_eq!(of_imm(total), count as i64);
    }

    #[test]
    fn worker_driver_child() {
        let Ok(case) = std::env::var("FAI_WORKER_DRIVER_CASE") else { return };
        if case == "outside-pool" {
            assert!(reactor().worker_poll.is_none());
            let result = block_on(Box::new(|| {
                assert!(reactor().worker_poll.is_none());
                let deadline = Instant::now() + Duration::from_millis(1);
                sleep_until(deadline);
                assert!(Instant::now() >= deadline);
                imm(42)
            }));
            assert_eq!(result, imm(42));
            return;
        }
        #[cfg(target_os = "linux")]
        if let Some(mode) = case.strip_prefix("subscription:") {
            return subscription_tests::exercise(mode);
        }
        #[cfg(unix)]
        if case == "short-read-window" {
            return simultaneous_reads(4096);
        }
        #[cfg(unix)]
        if case == "cached-read-window" {
            return simultaneous_reads(crate::receive_cache::CAPACITY);
        }
        #[cfg(unix)]
        if case == "cached-read-cancel" {
            return cancel_cached_read();
        }
        #[cfg(target_os = "linux")]
        if let Some(mode) = case.strip_prefix("batch-send:") {
            return small_writes::tests::exercise(mode);
        }
        #[cfg(target_os = "linux")]
        if let Some(mode) = case.strip_prefix("packet-clock:") {
            return super::timer_packets::tests::exercise(mode);
        }
        #[cfg(unix)]
        if let Some(mode) = case.strip_prefix("read-driver:") {
            return read_driver::tests::exercise(mode);
        }
        if case.starts_with("pool-") {
            return pool_handoffs(&case);
        }
        if case == "batch" {
            return idle_pool(4);
        }
        if case == "one" {
            return idle_pool(1);
        }
        if case == "startup" {
            // Hold the sole worker between its last empty search and the
            // blocking poll. The external submission cannot signal a waker
            // that has yet to be created.
            let (empty, searched) = std::sync::mpsc::sync_channel(0);
            let (installed, resume) = std::sync::mpsc::sync_channel(0);
            let (completed, result) = std::sync::mpsc::channel();
            let limit = Duration::from_secs(5);
            let worker = scheduler::spawn(Box::new(move || {
                assert!(REACTOR.get().is_none());
                empty.send(()).unwrap();
                resume.recv_timeout(limit).unwrap();
                assert!(matches!(poll_on_idle(), IdlePoll::Driven(None)));
                imm(1)
            }));
            searched.recv_timeout(limit).unwrap();
            let queued = scheduler::spawn(Box::new(move || {
                completed.send(()).unwrap();
                imm(2)
            }));
            assert!(REACTOR.get().is_none());
            assert!(reactor().worker_poll.is_some());
            installed.send(()).unwrap();
            // No further task, timer or socket operation can wake this poll.
            result.recv_timeout(limit).expect("queued task did not run");
            block_on(Box::new(move || {
                assert_eq!(scheduler::await_handle(&worker), imm(1));
                assert_eq!(scheduler::await_handle(&queued), imm(2));
                imm(0)
            }));
            return;
        }
        #[cfg(target_os = "linux")]
        if case == "shared-start" {
            // Start the scheduler without I/O. Every worker must have
            // finished its timed steals and reached an unbounded wait.
            block_on(Box::new(|| imm(1)));
            while !scheduler::all_in_unbounded_wait() {
                std::thread::yield_now();
            }
            assert!(REACTOR.get().is_none());
            block_on(Box::new(|| {
                assert!(reactor().worker_poll.is_some());
                imm(0)
            }));
            // No external submission can wake a stranded condition waiter.
            assert_eq!(settled_pool(), 2);
            return;
        }
        block_on(Box::new(|| {
            assert!(reactor().worker_poll.is_some());
            imm(0)
        }));
        match case.as_str() {
            "continuous-replies" | "continuous-input" => {
                continuous_input(case == "continuous-replies");
            }
            #[cfg(target_os = "linux")]
            "shared-occupied" => {
                assert!(shared_waits());
                assert_eq!(scheduler::cached_driver_stacks().unwrap_or_default(), 0);
                read_driver::tests::occupied();
            }
            #[cfg(target_os = "linux")]
            "shared-sockets" => shared_sockets(4),
            #[cfg(target_os = "linux")]
            "shared-limit" => {
                // Every pre-installation waiter must first run a callback.
                idle_pool(8);
                assert_eq!(settled_pool(), 2);
            }
            #[cfg(target_os = "linux")]
            "shared-replacement" => {
                idle_pool(8);
                shared_sockets(8);
            }
            #[cfg(target_os = "linux")]
            "shared-pair" => {
                // Taking one task can leave the second in the injector,
                // with no local remainder to trigger a refill notification.
                for _ in 0..32 {
                    assert_eq!(settled_pool(), 2);
                    idle_pool(2);
                }
            }
            #[cfg(target_os = "linux")]
            "shared-deadline" => shared_deadline(),
            #[cfg(target_os = "linux")]
            "shared-batches" => {
                for _ in 0..64 {
                    assert_eq!(settled_pool(), 2);
                    idle_pool(8);
                }
            }
            "polling-batch" => idle_pool(4),
            "polling-spawn" => {
                block_on(Box::new(|| {
                    while !scheduler::worker_is_polling() {
                        std::thread::yield_now();
                    }
                    let (tx, rx) = std::sync::mpsc::channel();
                    let child = scheduler::spawn(Box::new(move || {
                        tx.send(()).unwrap();
                        imm(19)
                    }));
                    // Hold this worker. Only the other worker can run the child.
                    rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    assert_eq!(scheduler::await_handle(&child), imm(19));
                    imm(0)
                }));
            }
            "busy-receiver" | "busy-gather" => {
                let gathered = case == "busy-gather";
                let result = block_on(Box::new(move || {
                    let active = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let observed = Arc::clone(&active);
                    let (mut socket, mut peer) = connected_pair();
                    let source = register(&mut socket).unwrap();
                    let conn =
                        net_handle_value(NetObject::Conn { sock: Mutex::new(socket), src: source });
                    let sent = if gathered {
                        let chunks =
                            crate::cons_list(&[crate::make_bytes(b"Q"), crate::make_bytes(b"2")]);
                        fai_net_send_many(crate::fai_dup(conn), chunks)
                    } else {
                        fai_net_send(crate::fai_dup(conn), crate::make_bytes(b"Q"))
                    };
                    assert_eq!(crate::read_int(crate::fai_data_tag(sent)), 0);
                    assert_eq!(sent, permanent_success());
                    crate::fai_drop(sent);
                    peer.write_all(b"R").unwrap();
                    let task = scheduler::spawn(Box::new(move || {
                        observed.store(true, Ordering::Release);
                        imm(1)
                    }));
                    let received = fai_net_recv(conn, crate::make_int(1));
                    assert!(active.load(Ordering::Acquire));
                    assert_eq!(crate::read_int(crate::fai_data_tag(received)), 0);
                    let bytes = crate::fai_data_field(received, 0);
                    // SAFETY: the returned Bytes owner is held through the read.
                    assert_eq!(unsafe { crate::bytes_bytes(bytes) }, b"R");
                    crate::fai_drop(bytes);
                    crate::fai_drop(received);
                    scheduler::await_handle(&task)
                }));
                assert_eq!(of_imm(result), 1);
            }
            "lone-receiver" => {
                // Outside a task no handoff is possible, even after the
                // scheduler has started on its own thread.
                scheduler::before_tcp_read(1);
                let result = block_on(Box::new(|| {
                    scheduler::note_tcp_write(1);
                    scheduler::before_tcp_read(1);
                    imm(42)
                }));
                assert_eq!(of_imm(result), 42);
            }
            "different-socket" | "next-turn" => {
                let other_socket = case == "different-socket";
                block_on(Box::new(move || {
                    let active = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let observed = Arc::clone(&active);
                    let reader = scheduler::spawn(Box::new(move || {
                        if other_socket {
                            scheduler::note_tcp_write(2);
                        }
                        scheduler::before_tcp_read(1);
                        // A mismatched read consumes the old hint as well.
                        scheduler::before_tcp_read(2);
                        assert!(!observed.load(Ordering::Acquire));
                        imm(1)
                    }));
                    let next = scheduler::spawn(Box::new(move || {
                        active.store(true, Ordering::Release);
                        imm(2)
                    }));
                    scheduler::note_tcp_write(1);
                    scheduler::await_handle(&reader);
                    scheduler::await_handle(&next)
                }));
            }
            "cancel-handoff" => {
                let result = block_on(Box::new(|| {
                    let (mut socket, mut peer) = connected_pair();
                    let source = register(&mut socket).unwrap();
                    peer.write_all(b"R").unwrap();
                    let reader = scheduler::spawn(Box::new(move || {
                        let socket = Mutex::new(socket);
                        scheduler::note_tcp_write(source.token);
                        let read = recv_value(&socket, &source, 1);
                        deregister(&source, &mut *socket.lock().unwrap());
                        assert_eq!(read.unwrap_err(), scheduler::CANCELLED_MESSAGE);
                        imm(42)
                    }));
                    let target = Arc::clone(&reader);
                    let canceller = scheduler::spawn(Box::new(move || {
                        scheduler::cancel_handle(&target);
                        imm(1)
                    }));
                    scheduler::await_handle(&canceller);
                    scheduler::await_handle(&reader)
                }));
                assert_eq!(of_imm(result), 42);
            }
            "busy-timer" | "polling-timer" => {
                // Hold the other worker so only the worker with a continuous
                // stream of runnable work can drive the poll.
                let release = if case == "polling-timer" {
                    let (entered, ready) = std::sync::mpsc::channel();
                    let (done, stay) = std::sync::mpsc::channel();
                    let _other = scheduler::spawn(Box::new(move || {
                        entered.send(()).unwrap();
                        stay.recv_timeout(Duration::from_secs(10)).unwrap();
                        imm(0)
                    }));
                    ready.recv_timeout(Duration::from_secs(5)).unwrap();
                    Some(done)
                } else {
                    None
                };
                let result = block_on(Box::new(move || {
                    let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let observed = Arc::clone(&fired);
                    let busy = scheduler::spawn(Box::new(move || {
                        for _ in 0..4096 {
                            if observed.load(Ordering::Acquire) {
                                return imm(1);
                            }
                            scheduler::unpark(scheduler::current_parked());
                            scheduler::park();
                        }
                        imm(0)
                    }));
                    let (_registration, _) =
                        reactor().timers.register(Instant::now(), scheduler::current_parked());
                    scheduler::park();
                    fired.store(true, Ordering::Release);
                    let status = scheduler::await_handle(&busy);
                    if let Some(done) = release {
                        done.send(()).unwrap();
                    }
                    status
                }));
                assert_eq!(of_imm(result), 1, "timer waited until the runnable queue emptied");
            }
            "network" => reactor_wakes_a_task_on_connection_and_readability(),
            "timer" => sleep_until_wakes_after_its_deadline(),
            "external" => {
                let result = block_on(Box::new(|| {
                    let channel = scheduler::channel(1);
                    let sender = Arc::clone(&channel);
                    let peer = std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(20));
                        scheduler::chan_send(&sender, imm(19));
                    });
                    let result = scheduler::chan_recv(&channel).unwrap();
                    peer.join().unwrap();
                    result
                }));
                assert_eq!(of_imm(result), 19);
            }
            "cancel" => {
                let result = block_on(Box::new(|| {
                    let task = scheduler::spawn(Box::new(|| {
                        sleep_until(Instant::now() + Duration::from_secs(600));
                        imm(i64::from(scheduler::is_cancelled()))
                    }));
                    let cancelled = Arc::clone(&task);
                    let peer = std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(20));
                        scheduler::cancel_handle(&cancelled);
                    });
                    let result = scheduler::await_handle(&task);
                    peer.join().unwrap();
                    result
                }));
                assert_eq!(of_imm(result), 1);
            }
            _ => panic!("unknown worker driver case"),
        }
    }

    #[track_caller]
    fn port_case(value: i64, expected: Result<u16, &'static str>) {
        let _guard = crate::tests::lock();
        let base = crate::live_count();
        assert_eq!(take_port(crate::make_int(value)), expected);
        assert_eq!(crate::live_count(), base);
    }

    #[test]
    fn port_zero_is_preserved() {
        port_case(0, Ok(0));
    }
    #[test]
    fn maximum_port_is_preserved() {
        port_case(65535, Ok(65535));
    }
    #[test]
    fn negative_ports_are_rejected() {
        port_case(-1, Err("port must be in 0..65535"));
    }
    #[test]
    fn oversized_ports_do_not_wrap() {
        port_case(65536, Err("port must be in 0..65535"));
    }
    #[test]
    fn maximum_boxed_port_is_released() {
        port_case(i64::MAX, Err("port must be in 0..65535"));
    }
    #[test]
    fn minimum_boxed_port_is_released() {
        port_case(i64::MIN, Err("port must be in 0..65535"));
    }

    fn imm(n: i64) -> crate::Value {
        (n << 1) | 1
    }
    fn of_imm(v: crate::Value) -> i64 {
        v >> 1
    }

    fn pending_waiters(dir: &Mutex<Readiness>) -> usize {
        dir.lock().unwrap().waiters.len()
    }

    pub(super) fn wait_for_registrations(dir: &Mutex<Readiness>, count: usize) {
        while pending_waiters(dir) < count {
            std::thread::yield_now();
        }
    }

    fn unregistered_source() -> Arc<IoSource> {
        Arc::new(IoSource {
            token: usize::MAX,
            watched: AtomicU8::new(WATCH_BOTH),
            read: Mutex::new(Readiness::default()),
            write: Mutex::new(Readiness::default()),
        })
    }

    #[track_caller]
    fn assert_io_registration_is_atomic(read: bool) {
        let source = unregistered_source();
        let direction = if read { &source.read } else { &source.write };
        let (attempted, receive_attempt) = std::sync::mpsc::channel();
        let wake_source = Arc::clone(&source);
        let waker = std::thread::spawn(move || {
            if receive_attempt.recv().is_ok() {
                let direction = if read { &wake_source.read } else { &wake_source.write };
                wake_direction(direction);
            }
        });
        let task_source = Arc::clone(&source);
        let result = block_on(Box::new(move || {
            let direction = if read { &task_source.read } else { &task_source.write };
            let mut protected = false;
            let result: io::Result<()> = try_io(direction, || {
                // Another operation must not consume the readiness latch after
                // this failed probe but before its waiter has been registered.
                protected = direction.try_lock().is_err();
                attempted.send(()).unwrap();
                Err(io::ErrorKind::WouldBlock.into())
            });
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
            assert_eq!(pending_waiters(direction), 0);
            imm(i64::from(protected))
        }));
        assert_eq!(result, imm(1));
        waker.join().unwrap();
        assert_eq!(pending_waiters(direction), 0);
    }

    #[test]
    fn failed_read_probe_registers_before_another_reader_can_consume_readiness() {
        assert_io_registration_is_atomic(true);
    }

    #[test]
    fn failed_write_probe_registers_before_another_writer_can_consume_readiness() {
        assert_io_registration_is_atomic(false);
    }

    #[test]
    fn successful_io_does_not_consume_a_pending_readiness_edge() {
        let source = unregistered_source();
        wake_direction(&source.read);
        assert_eq!(try_io(&source.read, || Ok(7)).unwrap(), 7);
        assert!(source.read.lock().unwrap().ready);
        assert_eq!(pending_waiters(&source.read), 0);
    }

    #[track_caller]
    fn stale_edge_registers_before_retry(read: bool) {
        let source = unregistered_source();
        let direction = if read { &source.read } else { &source.write };
        wake_direction(direction);
        let (attempted, receive) = std::sync::mpsc::channel();
        let wake_source = Arc::clone(&source);
        let waker = std::thread::spawn(move || {
            receive.recv().unwrap();
            let direction = if read { &wake_source.read } else { &wake_source.write };
            let registered = direction.lock().unwrap().waiters.len();
            wake_direction(direction);
            registered
        });
        let task_source = Arc::clone(&source);
        block_on(Box::new(move || {
            let direction = if read { &task_source.read } else { &task_source.write };
            let result: io::Result<()> = try_io(direction, || {
                attempted.send(()).unwrap();
                Err(io::ErrorKind::WouldBlock.into())
            });
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
            imm(0)
        }));
        assert_eq!(waker.join().unwrap(), 1);
    }

    #[test]
    fn stale_read_edge_registers_before_retry() {
        stale_edge_registers_before_retry(true);
    }

    #[test]
    fn stale_write_edge_registers_before_retry() {
        stale_edge_registers_before_retry(false);
    }

    #[test]
    fn failed_io_releases_readiness_without_parking() {
        let source = unregistered_source();
        wake_direction(&source.read);
        let error: io::Result<()> =
            try_io(&source.read, || Err(io::ErrorKind::ConnectionReset.into()));
        assert_eq!(error.unwrap_err().kind(), io::ErrorKind::ConnectionReset);
        assert!(source.read.try_lock().is_ok());
        assert_eq!(pending_waiters(&source.read), 0);
        assert!(source.read.lock().unwrap().ready, "only WouldBlock invalidates readiness");
    }

    #[track_caller]
    fn assert_two_direction_waiters(read: bool) {
        let source = unregistered_source();
        let wait_fn = if read { wait_readable } else { wait_writable };
        let dir = if read { &source.read } else { &source.write };
        let first = {
            let source = Arc::clone(&source);
            scheduler::spawn(Box::new(move || {
                wait_fn(&source);
                imm(1)
            }))
        };
        wait_for_registrations(dir, 1);
        let second = {
            let source = Arc::clone(&source);
            scheduler::spawn(Box::new(move || {
                wait_fn(&source);
                imm(2)
            }))
        };
        wait_for_registrations(dir, 2);
        wake_direction(dir);
        let result = block_on(Box::new(move || {
            imm(of_imm(scheduler::await_handle(&first)) + of_imm(scheduler::await_handle(&second)))
        }));
        assert_eq!(result, imm(3));
        assert_eq!(pending_waiters(dir), 0);
    }

    #[test]
    fn concurrent_read_waiters_share_one_readiness_edge() {
        assert_two_direction_waiters(true);
    }

    #[test]
    fn concurrent_write_waiters_share_one_readiness_edge() {
        assert_two_direction_waiters(false);
    }

    #[test]
    fn cancelled_readiness_waiter_unregisters_without_an_event() {
        let source = unregistered_source();
        let (done, completed) = std::sync::mpsc::channel();
        let handle = {
            let source = Arc::clone(&source);
            scheduler::spawn(Box::new(move || {
                wait_readable(&source);
                done.send(()).unwrap();
                imm(0)
            }))
        };
        wait_for_registrations(&source.read, 1);
        scheduler::cancel_handle(&handle);
        completed.recv().unwrap();
        assert_eq!(pending_waiters(&source.read), 0);
        block_on(Box::new(move || scheduler::await_handle(&handle)));
    }

    #[test]
    fn cancelled_waiter_after_a_stale_probe_unregisters_without_an_event() {
        let source = unregistered_source();
        wake_direction(&source.read);
        let (done, completed) = std::sync::mpsc::channel();
        let handle = {
            let source = Arc::clone(&source);
            scheduler::spawn(Box::new(move || {
                let result: io::Result<()> =
                    try_io(&source.read, || Err(io::ErrorKind::WouldBlock.into()));
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
                done.send(()).unwrap();
                imm(0)
            }))
        };
        wait_for_registrations(&source.read, 1);
        scheduler::cancel_handle(&handle);
        completed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(pending_waiters(&source.read), 0);
        assert!(!source.read.lock().unwrap().ready);
        block_on(Box::new(move || scheduler::await_handle(&handle)));
    }

    #[test]
    fn cancelling_one_readiness_waiter_preserves_the_other() {
        cancel_one_of_two_waiters(false);
    }

    #[test]
    fn cancelling_the_inline_waiter_preserves_the_second() {
        cancel_one_of_two_waiters(true);
    }

    #[test]
    fn one_waiter_per_direction_uses_no_overflow_storage() {
        let source = unregistered_source();
        let parked = Arc::clone(&source);
        let reader = scheduler::spawn(Box::new(move || {
            wait_readable(&parked);
            imm(1)
        }));
        wait_for_registrations(&source.read, 1);
        {
            let r = source.read.lock().unwrap();
            assert!(r.waiters.first.is_some());
            assert_eq!(r.waiters.more.capacity(), 0);
        }
        wake_direction(&source.read);
        let read = block_on(Box::new(move || scheduler::await_handle(&reader)));
        assert_eq!(read, imm(1));
        assert_eq!(pending_waiters(&source.read), 0);
    }

    #[test]
    fn a_spurious_wake_removes_the_old_wait_before_the_same_task_retries() {
        let source = unregistered_source();
        let waiting = Arc::clone(&source);
        let (signal, next) = std::sync::mpsc::channel();
        let task = scheduler::spawn(Box::new(move || {
            signal.send(Some(scheduler::current_parked())).unwrap();
            wait_readable(&waiting);
            signal.send(None).unwrap();
            wait_readable(&waiting);
            imm(42)
        }));
        let wake = next.recv().unwrap().unwrap();
        wait_for_registrations(&source.read, 1);
        scheduler::unpark(wake);
        assert!(next.recv().unwrap().is_none());
        wait_for_registrations(&source.read, 1);
        {
            let readiness = source.read.lock().unwrap();
            assert!(readiness.waiters.first.is_some());
            assert_eq!(readiness.waiters.more.capacity(), 0);
        }
        wake_direction(&source.read);
        let result = block_on(Box::new(move || scheduler::await_handle(&task)));
        assert_eq!(result, imm(42));
        assert_eq!(pending_waiters(&source.read), 0);
    }

    #[track_caller]
    fn cancel_one_of_two_waiters(cancel_first: bool) {
        let source = unregistered_source();
        let (done, completed) = std::sync::mpsc::channel();
        let first = {
            let source = Arc::clone(&source);
            let done = done.clone();
            scheduler::spawn(Box::new(move || {
                wait_readable(&source);
                done.send(1).unwrap();
                imm(1)
            }))
        };
        wait_for_registrations(&source.read, 1);
        let second = {
            let source = Arc::clone(&source);
            scheduler::spawn(Box::new(move || {
                wait_readable(&source);
                done.send(2).unwrap();
                imm(2)
            }))
        };
        wait_for_registrations(&source.read, 2);
        let (cancelled, remaining) = if cancel_first { (1, 2) } else { (2, 1) };
        scheduler::cancel_handle(if cancel_first { &first } else { &second });
        assert_eq!(completed.recv().unwrap(), cancelled);
        assert_eq!(pending_waiters(&source.read), 1);
        wake_direction(&source.read);
        assert_eq!(completed.recv().unwrap(), remaining);
        block_on(Box::new(move || {
            scheduler::await_handle(&first);
            scheduler::await_handle(&second)
        }));
    }

    #[test]
    fn read_and_write_readiness_are_independent() {
        let source = unregistered_source();
        let (done, completed) = std::sync::mpsc::channel();
        let reader = {
            let source = Arc::clone(&source);
            let done = done.clone();
            scheduler::spawn(Box::new(move || {
                wait_readable(&source);
                done.send("read").unwrap();
                imm(0)
            }))
        };
        let writer = {
            let source = Arc::clone(&source);
            scheduler::spawn(Box::new(move || {
                wait_writable(&source);
                done.send("write").unwrap();
                imm(0)
            }))
        };
        wait_for_registrations(&source.read, 1);
        wait_for_registrations(&source.write, 1);
        wake_direction(&source.read);
        assert_eq!(completed.recv().unwrap(), "read");
        assert_eq!(pending_waiters(&source.write), 1);
        wake_direction(&source.write);
        assert_eq!(completed.recv().unwrap(), "write");
        block_on(Box::new(move || {
            scheduler::await_handle(&reader);
            scheduler::await_handle(&writer)
        }));
    }

    #[test]
    fn returning_waiter_does_not_erase_a_latched_edge() {
        let source = unregistered_source();
        let (done, completed) = std::sync::mpsc::channel();
        let waiter = {
            let source = Arc::clone(&source);
            scheduler::spawn(Box::new(move || {
                wait_readable(&source);
                done.send(()).unwrap();
                imm(0)
            }))
        };
        wait_for_registrations(&source.read, 1);
        wake_direction(&source.read);
        completed.recv().unwrap();
        assert!(source.read.lock().unwrap().ready);
        block_on(Box::new(move || {
            wait_readable(&source);
            assert!(!source.read.lock().unwrap().ready);
            scheduler::await_handle(&waiter)
        }));
    }

    pub(super) fn connected_pair() -> (TcpStream, std::net::TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let peer = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        stream.set_nonblocking(true).unwrap();
        (TcpStream::from_std(stream), peer)
    }

    #[track_caller]
    fn receive_snapshot(capacity: usize) {
        let _guard = crate::tests::lock();
        let baseline = crate::live_count();
        let (mut stream, mut peer) = connected_pair();
        let source = register(&mut stream).unwrap();
        block_on(Box::new(move || {
            let stream = Mutex::new(stream);
            peer.write_all(b"longer payload").unwrap();
            let first = recv_value(&stream, &source, capacity).unwrap();
            peer.write_all(b"ok").unwrap();
            let second = recv_value(&stream, &source, capacity).unwrap();
            // SAFETY: both reads returned owned live Bytes values.
            unsafe {
                assert_eq!(crate::bytes_bytes(first), b"longer payload");
                assert_eq!(crate::bytes_bytes(second), b"ok");
            }
            crate::fai_drop(first);
            crate::fai_drop(second);
            deregister(&source, &mut *stream.lock().unwrap());
            imm(0)
        }));
        assert_eq!(crate::live_count(), baseline);
    }

    #[test]
    fn receive_at_small_stack_limit_returns_independent_bytes() {
        receive_snapshot(256);
    }

    #[test]
    fn receive_above_small_stack_limit_returns_independent_bytes() {
        receive_snapshot(257);
    }

    #[test]
    fn receive_at_scratch_limit_returns_independent_bytes() {
        receive_snapshot(4096);
    }

    #[test]
    fn receive_above_scratch_limit_returns_independent_bytes() {
        receive_snapshot(4097);
    }

    #[cfg(unix)]
    #[test]
    fn a_short_tcp_read_leaves_spare_storage_untouched() {
        let (mut stream, mut peer) = connected_pair();
        let source = register(&mut stream).unwrap();
        block_on(Box::new(move || {
            let socket = Mutex::new(stream);
            let mut storage = [MaybeUninit::new(0xa5); 256];
            peer.write_all(&[0xf0]).unwrap();
            assert_eq!(recv_into(&socket, &source, &mut storage).unwrap(), [0xf0]);
            // SAFETY: every slot initially contained the sentinel byte.
            assert_eq!(unsafe { storage[1..].assume_init_ref() }, [0xa5; 255]);
            deregister(&source, &mut *socket.lock().unwrap());
            imm(0)
        }));
    }

    #[test]
    fn eof_after_a_large_receive_exposes_no_previous_bytes() {
        let _guard = crate::tests::lock();
        let before = (crate::live_count(), crate::live_bytes());
        let (mut stream, mut peer) = connected_pair();
        let source = register(&mut stream).unwrap();
        block_on(Box::new(move || {
            let socket = Mutex::new(stream);
            peer.write_all(&[0x80]).unwrap();
            peer.shutdown(Shutdown::Write).unwrap();
            let payload = recv_value(&socket, &source, 8192).unwrap();
            let eof = recv_value(&socket, &source, 8192).unwrap();
            // SAFETY: both results are live Bytes owners.
            unsafe {
                assert_eq!(crate::bytes_bytes(payload), [0x80]);
                assert!(crate::bytes_bytes(eof).is_empty());
            }
            crate::fai_drop(payload);
            crate::fai_drop(eof);
            deregister(&source, &mut *socket.lock().unwrap());
            imm(0)
        }));
        assert_eq!((crate::live_count(), crate::live_bytes()), before);
    }

    #[test]
    fn stack_receive_buffer_survives_suspension() {
        let _guard = crate::tests::lock();
        let baseline = crate::live_count();
        let (mut stream, mut peer) = connected_pair();
        let source = register(&mut stream).unwrap();
        let socket = Arc::new(Mutex::new(stream));
        let task = {
            let source = Arc::clone(&source);
            let socket = Arc::clone(&socket);
            scheduler::spawn(Box::new(move || {
                let bytes = recv_value(&socket, &source, 4096).unwrap();
                // SAFETY: the completed read owns this Bytes value.
                assert_eq!(unsafe { crate::bytes_bytes(bytes) }, b"resumed");
                crate::fai_drop(bytes);
                imm(0)
            }))
        };
        wait_for_registrations(&source.read, 1);
        peer.write_all(b"resumed").unwrap();
        block_on(Box::new(move || scheduler::await_handle(&task)));
        deregister(&source, &mut *socket.lock().unwrap());
        assert_eq!(crate::live_count(), baseline);
    }

    #[test]
    fn stack_receive_respects_zero_and_small_read_limits() {
        let _guard = crate::tests::lock();
        let baseline = crate::live_count();
        let (mut stream, mut peer) = connected_pair();
        let source = register(&mut stream).unwrap();
        peer.write_all(b"abc").unwrap();
        block_on(Box::new(move || {
            let socket = Mutex::new(stream);
            let empty = recv_value(&socket, &source, 0).unwrap();
            let first = recv_value(&socket, &source, 1).unwrap();
            let rest = recv_value(&socket, &source, 2).unwrap();
            // SAFETY: all three results are live owned Bytes values.
            unsafe {
                assert!(crate::bytes_bytes(empty).is_empty());
                assert_eq!(crate::bytes_bytes(first), b"a");
                assert_eq!(crate::bytes_bytes(rest), b"bc");
            }
            crate::fai_drop(empty);
            crate::fai_drop(first);
            crate::fai_drop(rest);
            deregister(&source, &mut *socket.lock().unwrap());
            imm(0)
        }));
        assert_eq!(crate::live_count(), baseline);
    }

    #[test]
    fn concurrent_tcp_reads_complete_from_one_shared_socket() {
        let (mut stream, mut peer) = connected_pair();
        let source = register(&mut stream).unwrap();
        let stream = Arc::new(Mutex::new(stream));
        let readers: Vec<_> = (0..2)
            .map(|_| {
                let stream = Arc::clone(&stream);
                let source = Arc::clone(&source);
                scheduler::spawn(Box::new(move || {
                    let data = recv_loop(&stream, &source, 1).unwrap();
                    imm(i64::from(data[0]))
                }))
            })
            .collect();
        wait_for_registrations(&source.read, 2);
        peer.write_all(b"ab").unwrap();
        let result = block_on(Box::new(move || {
            imm(readers.iter().map(|h| of_imm(scheduler::await_handle(h))).sum())
        }));
        assert_eq!(result, imm(i64::from(b'a' + b'b')));
        deregister(&source, &mut *stream.lock().unwrap());
    }

    #[test]
    fn closing_a_connection_wakes_all_readers() {
        let (mut stream, _peer) = connected_pair();
        let source = register(&mut stream).unwrap();
        let stream = Arc::new(Mutex::new(stream));
        let readers: Vec<_> = (0..2)
            .map(|_| {
                let stream = Arc::clone(&stream);
                let source = Arc::clone(&source);
                scheduler::spawn(Box::new(move || {
                    let closed =
                        recv_loop(&stream, &source, 1).map_or(true, |data| data.is_empty());
                    imm(i64::from(closed))
                }))
            })
            .collect();
        wait_for_registrations(&source.read, 2);
        close_connection(&stream, &source);
        let result = block_on(Box::new(move || {
            imm(readers.iter().map(|h| of_imm(scheduler::await_handle(h))).sum())
        }));
        assert_eq!(result, imm(2));
        deregister(&source, &mut *stream.lock().unwrap());
    }

    #[test]
    fn concurrent_udp_reads_complete_from_one_shared_socket() {
        let mut socket = mio::net::UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = socket.local_addr().unwrap();
        let source = register(&mut socket).unwrap();
        let socket = Arc::new(Mutex::new(socket));
        let readers: Vec<_> = (0..2)
            .map(|_| {
                let socket = Arc::clone(&socket);
                let source = Arc::clone(&source);
                scheduler::spawn(Box::new(move || {
                    let (data, _) = udp_recv_loop(&socket, &source, 1).unwrap();
                    imm(i64::from(data[0]))
                }))
            })
            .collect();
        wait_for_registrations(&source.read, 2);
        let peer = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        peer.send_to(b"a", address).unwrap();
        peer.send_to(b"b", address).unwrap();
        let result = block_on(Box::new(move || {
            imm(readers.iter().map(|h| of_imm(scheduler::await_handle(h))).sum())
        }));
        assert_eq!(result, imm(i64::from(b'a' + b'b')));
        deregister(&source, &mut *socket.lock().unwrap());
    }

    fn accept_after(kind: io::ErrorKind) {
        let mut attempts = [Err(io::Error::from(kind)), Ok(17)].into_iter();
        assert_eq!(accept_pending(|| attempts.next().unwrap()), Ok(17));
        assert!(attempts.next().is_none());
    }

    #[test]
    fn a_pending_peer_abort_does_not_end_accept() {
        accept_after(io::ErrorKind::ConnectionAborted);
    }

    #[test]
    fn a_pending_peer_reset_does_not_end_accept() {
        accept_after(io::ErrorKind::ConnectionReset);
    }

    #[test]
    fn a_listener_failure_returns_without_a_retry() {
        let mut attempts = [Err(io::Error::other("out of descriptors")), Ok(17)].into_iter();
        assert_eq!(accept_pending(|| attempts.next().unwrap()), Err("out of descriptors".into()));
        assert_eq!(attempts.next().unwrap().unwrap(), 17);
    }

    #[test]
    fn accepted_tcp_streams_disable_nagle() {
        let mut listener = mio::net::TcpListener::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = listener.local_addr().unwrap();
        let source = register(&mut listener).unwrap();
        let peer = std::net::TcpStream::connect(address).unwrap();
        let enabled = block_on(Box::new(move || {
            let mut listener = Mutex::new(listener);
            let connection = accept_loop(&listener, &source).unwrap();
            deregister(&source, listener.get_mut().unwrap());
            let NetObject::Conn { sock, .. } = &connection else { unreachable!() };
            let setting = sock.lock().unwrap().nodelay().unwrap();
            imm(i64::from(setting))
        }));
        drop(peer);
        assert_eq!(enabled, imm(1));
    }

    #[test]
    fn concurrent_accepts_complete_from_one_listener() {
        let mut listener = mio::net::TcpListener::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = listener.local_addr().unwrap();
        let source = register(&mut listener).unwrap();
        let listener = Arc::new(Mutex::new(listener));
        let acceptors: Vec<_> = (0..2)
            .map(|_| {
                let listener = Arc::clone(&listener);
                let source = Arc::clone(&source);
                scheduler::spawn(Box::new(move || {
                    drop(accept_loop(&listener, &source).unwrap());
                    imm(1)
                }))
            })
            .collect();
        wait_for_registrations(&source.read, 2);
        let _first = std::net::TcpStream::connect(address).unwrap();
        let _second = std::net::TcpStream::connect(address).unwrap();
        let result = block_on(Box::new(move || {
            imm(acceptors.iter().map(|h| of_imm(scheduler::await_handle(h))).sum())
        }));
        assert_eq!(result, imm(2));
        deregister(&source, &mut *listener.lock().unwrap());
    }

    #[track_caller]
    fn assert_connect_registration_cleanup(case: &str) {
        use wait_timeout::ChildExt;

        // The source table is process-global; isolate its exact cardinality from
        // other networking tests running on the test harness's threads.
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "reactor::tests::connect_registration_worker", "--nocapture"])
            .env("FAI_CONNECT_REGISTRATION_CASE", case)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let finished = child.wait_timeout(Duration::from_secs(30)).unwrap().is_some();
        if !finished {
            child.kill().unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            finished && output.status.success(),
            "connect cleanup case {case} failed (finished: {finished}): {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn cancelled_connect_removes_its_registration() {
        assert_connect_registration_cleanup("cancelled");
    }

    #[test]
    fn refused_connects_do_not_accumulate_registrations() {
        assert_connect_registration_cleanup("refused");
    }

    #[test]
    fn successful_connect_owns_registration_until_close() {
        assert_connect_registration_cleanup("success");
    }

    #[test]
    fn late_readiness_does_not_restore_a_removed_registration() {
        assert_connect_registration_cleanup("late-event");
    }

    #[test]
    fn connect_registration_worker() {
        let Ok(case) = std::env::var("FAI_CONNECT_REGISTRATION_CASE") else { return };
        let baseline = reactor().sources.lock().unwrap().len();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = i64::from(listener.local_addr().unwrap().port());
        match case.as_str() {
            "cancelled" => {
                block_on(Box::new(move || {
                    let gate = scheduler::channel(1);
                    let task = scheduler::spawn(Box::new(move || {
                        scheduler::chan_recv(&gate);
                        let result = fai_net_connect(crate::make_string(b"127.0.0.1"), imm(port));
                        assert_eq!(crate::data_tag_of(result), 1);
                        crate::fai_drop(result);
                        imm(0)
                    }));
                    scheduler::cancel_handle(&task);
                    scheduler::await_handle(&task)
                }));
            }
            "refused" => {
                // Port zero cannot name a listening service. Using the primary
                // loopback address avoids platform-dependent routing timeouts.
                block_on(Box::new(move || {
                    for _ in 0..16 {
                        let result = fai_net_connect(crate::make_string(b"127.0.0.1"), imm(0));
                        assert_eq!(crate::data_tag_of(result), 1);
                        crate::fai_drop(result);
                    }
                    imm(0)
                }));
            }
            "success" | "late-event" => {
                let late = case == "late-event";
                block_on(Box::new(move || {
                    // SAFETY: connect returns a standard Result; success is
                    // expected against the live loopback listener.
                    let connection = unsafe {
                        unwrap_ok(fai_net_connect(crate::make_string(b"127.0.0.1"), imm(port)))
                    };
                    assert_eq!(reactor().sources.lock().unwrap().len(), baseline + 1);
                    let source = {
                        let object = net_of(connection);
                        let NetObject::Conn { src, .. } = &**object else { panic!("connection") };
                        Arc::clone(src)
                    };
                    fai_net_close(connection);
                    if late {
                        // The poll thread may have cloned the source just before
                        // deregistration. Such an already-delivered event is safe.
                        wake_direction(&source.read);
                        wake_direction(&source.write);
                    }
                    imm(0)
                }));
            }
            _ => panic!("unknown connect test"),
        }
        assert_eq!(reactor().sources.lock().unwrap().len(), baseline);
    }

    #[test]
    fn reactor_wakes_a_task_on_connection_and_readability() {
        // Exercises the whole reactor path end to end against a plain blocking std
        // peer: a non-blocking connect completes asynchronously (the socket becomes
        // *writable* once connected), and a byte the peer sends later arrives
        // asynchronously (the socket becomes *readable*). The task parks on each and
        // the reactor (poll thread + readiness latch) wakes it — covering both
        // directions of [`wait_writable`]/[`wait_readable`].
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            // Send a byte a little later, so the client must park on readability.
            std::thread::sleep(std::time::Duration::from_millis(20));
            stream.write_all(b"x").expect("write");
            std::thread::sleep(std::time::Duration::from_millis(20));
            drop(stream);
        });

        let r = block_on(Box::new(move || {
            let mut client = TcpStream::connect(addr).expect("connect");
            let src = register(&mut client).expect("register");
            finish_connect(&mut client, &src).expect("connect");
            // Read the peer's byte, parking on readability until it arrives.
            let mut buf = [0u8; 1];
            let n = loop {
                match client.read(&mut buf) {
                    Ok(n) => break n,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => wait_readable(&src),
                    Err(e) => panic!("read: {e}"),
                }
            };
            deregister(&src, &mut client);
            imm(i64::from(n == 1 && buf[0] == b'x'))
        }));

        assert_eq!(of_imm(r), 1, "the task connected, then woke to read the byte");
        peer.join().expect("peer thread");
    }

    #[test]
    fn is_connected_reports_true_for_connected_pair() {
        let (client, _peer) = connected_pair();
        assert!(is_connected(&client).expect("is_connected"));
    }

    /// Unwraps a `Result` value built by the net ops: `Ok` (tag 0) yields the
    /// duplicated payload; `Err` (tag 1) panics with the error string.
    ///
    /// # Safety
    /// `result` is a boxed `Result` cell (an `Ok`/`Err` data value).
    unsafe fn unwrap_ok(result: Value) -> Value {
        // SAFETY: a `Result` is a boxed data cell with its tag and one field inline.
        unsafe {
            let p = crate::as_obj(result);
            let tag = crate::object_data_tag(p);
            let field = crate::read_i64(p, crate::data_offset(p));
            if tag != 0 {
                let msg = String::from_utf8_lossy(crate::string_bytes(field)).into_owned();
                panic!("expected Ok, got Err: {msg}");
            }
            let v = crate::fai_dup(field);
            crate::fai_drop(result);
            v
        }
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn tcp_listener_honors_the_kernel_accept_backlog() {
        use std::os::fd::AsRawFd;

        let _guard = crate::tests::lock();
        let limit: u32 = std::fs::read_to_string("/proc/sys/net/core/somaxconn")
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: Net.listen returns a boxed Result containing the listener.
        let listener = unsafe { unwrap_ok(fai_net_listen(imm(0))) };
        let backlog = {
            let object = net_of(listener);
            let NetObject::Listener { sock, .. } = &**object else { unreachable!() };
            let socket = sock.lock().unwrap();
            // Linux reports the actual maximum pending queue in tcpi_sacked
            // on a listening socket. This avoids racing a burst of clients.
            let mut info = MaybeUninit::<libc::tcp_info>::zeroed();
            let mut len = size_of::<libc::tcp_info>() as libc::socklen_t;
            // SAFETY: the live socket is locked. Both output pointers refer
            // to writable storage of the supplied size for this call.
            let result = unsafe {
                libc::getsockopt(
                    socket.as_raw_fd(),
                    libc::IPPROTO_TCP,
                    libc::TCP_INFO,
                    info.as_mut_ptr().cast(),
                    &mut len,
                )
            };
            assert_eq!(result, 0, "{}", io::Error::last_os_error());
            // SAFETY: tcp_info contains integer fields, initially zeroed.
            unsafe { info.assume_init().tcpi_sacked }
        };
        fai_net_close(listener);
        assert_eq!(backlog, limit);
    }

    #[test]
    fn tcp_loopback_echo_through_the_net_ops() {
        let _guard = crate::tests::lock();
        let before = (crate::live_count(), crate::live_bytes());
        // A full TCP round trip through the runtime `fai_net_*` operations: a server
        // task accepts one connection, reads, and echoes; the client connects,
        // sends, and reads the echo back — all on the scheduler, parking on the
        // reactor at each would-block. Drives accept/connect/send/recv/close and the
        // `Bytes` payloads end to end.
        let result = block_on(Box::new(|| {
            // SAFETY: each `fai_net_*` returns a `Result`; `unwrap_ok` extracts `Ok`.
            unsafe {
                let listener = unwrap_ok(fai_net_listen(imm(0)));
                let port = of_imm(fai_net_local_port(crate::fai_dup(listener)));

                let server = crate::scheduler::spawn(Box::new(move || {
                    let conn = unwrap_ok(fai_net_accept(listener));
                    let data = unwrap_ok(fai_net_recv(crate::fai_dup(conn), imm(64)));
                    let _ = unwrap_ok(fai_net_send(crate::fai_dup(conn), data));
                    fai_net_close(conn);
                    imm(0)
                }));

                let host = crate::make_string(b"127.0.0.1");
                let conn = unwrap_ok(fai_net_connect(host, imm(port)));
                let sent = crate::make_bytes(b"ping");
                let _ = unwrap_ok(fai_net_send(crate::fai_dup(conn), sent));
                let echo = unwrap_ok(fai_net_recv(crate::fai_dup(conn), imm(64)));
                let ok = crate::bytes_bytes(echo) == b"ping";
                crate::fai_drop(echo);
                fai_net_close(conn);
                crate::scheduler::await_handle(&server);
                imm(i64::from(ok))
            }
        }));
        assert_eq!(of_imm(result), 1, "the client received the echoed bytes");
        assert_eq!((crate::live_count(), crate::live_bytes()), before);
    }

    /// Reads a `(Bytes, String, Int)` datagram tuple (`udpRecv`'s payload), dupping
    /// each field out and dropping the tuple.
    ///
    /// # Safety
    /// `t` is a boxed tag-0 data value with three fields.
    unsafe fn read_datagram(t: Value) -> (Value, Value, Value) {
        // SAFETY: `t` is a boxed 3-tuple; its fields are inline.
        unsafe {
            let p = crate::as_obj(t);
            let offset = crate::data_offset(p);
            let data = crate::fai_dup(crate::read_i64(p, offset));
            let host = crate::fai_dup(crate::read_i64(p, offset + 8));
            let port = crate::fai_dup(crate::read_i64(p, offset + 16));
            crate::fai_drop(t);
            (data, host, port)
        }
    }

    #[test]
    fn udp_loopback_roundtrip_through_the_net_ops() {
        let _guard = crate::tests::lock();
        let before = (crate::live_count(), crate::live_bytes());
        // A UDP round trip through the runtime `fai_udp_*` operations: a client
        // socket sends a datagram to a server socket, which receives it (with the
        // sender's address) and echoes it back to that address; the client then
        // receives the echo. Datagrams are buffered by the kernel, so this runs in
        // one task — each `udpRecv` parks on the reactor until its datagram arrives.
        let result = block_on(Box::new(|| {
            // SAFETY: each `fai_udp_*` returns a `Result`; `unwrap_ok` extracts `Ok`.
            unsafe {
                let server = unwrap_ok(fai_udp_bind(imm(0)));
                let server_port = of_imm(fai_udp_local_port(crate::fai_dup(server)));
                let client = unwrap_ok(fai_udp_bind(imm(0)));

                let host = crate::make_string(b"127.0.0.1");
                let payload = crate::make_bytes(b"ping");
                let _ = unwrap_ok(fai_udp_send(
                    crate::fai_dup(client),
                    host,
                    imm(server_port),
                    payload,
                ));

                // The server receives the datagram and its sender, then echoes back.
                let (data, from_host, from_port) =
                    read_datagram(unwrap_ok(fai_udp_recv(crate::fai_dup(server), imm(64))));
                let _ = unwrap_ok(fai_udp_send(crate::fai_dup(server), from_host, from_port, data));

                // The client receives the echo.
                let (echo, echo_host, echo_port) =
                    read_datagram(unwrap_ok(fai_udp_recv(crate::fai_dup(client), imm(64))));
                let ok = crate::bytes_bytes(echo) == b"ping";
                crate::fai_drop(echo);
                crate::fai_drop(echo_host);
                crate::fai_drop(echo_port);

                fai_udp_close(server);
                fai_udp_close(client);
                imm(i64::from(ok))
            }
        }));
        assert_eq!(of_imm(result), 1, "the client received the echoed datagram");
        assert_eq!((crate::live_count(), crate::live_bytes()), before);
    }

    #[test]
    fn first_timer_in_another_queue_needs_a_globally_earlier_deadline_to_wake() {
        let now = Instant::now();
        let queues = TimerQueues::new(3);
        let register = |queue, ms| {
            queues.register_at(queue, now + Duration::from_millis(ms), scheduler::idle_waiter())
        };
        let (first, wake) = register(0, 2);
        assert!(wake);
        let (later, wake) = register(1, 4);
        assert!(!wake);
        let (same, wake) = register(2, 2);
        assert!(!wake);
        let (before, wake) = register(1, 1);
        assert!(wake);
        assert_eq!(queues.first(), Some(before.key.0));
        drop(before);
        assert_eq!(queues.first(), Some(first.key.0));
        drop(first);
        assert_eq!(queues.first(), Some(same.key.0));
        drop(same);
        assert_eq!(queues.first(), Some(later.key.0));
        drop(later);
        assert_eq!(queues.first(), None);
    }

    #[test]
    fn expiry_merges_equal_deadlines_in_registration_order_after_cancellation() {
        let now = Instant::now();
        let queues = TimerQueues::new(4);
        let late = now + Duration::from_millis(1);
        let (first, _) = queues.register_at(3, now, scheduler::idle_waiter());
        let (later, _) = queues.register_at(0, late, scheduler::idle_waiter());
        let (second, _) = queues.register_at(0, now, scheduler::idle_waiter());
        let (cancel, _) = queues.register_at(3, now, scheduler::idle_waiter());
        let (third, _) = queues.register_at(1, now, scheduler::idle_waiter());
        std::thread::scope(|scope| {
            scope.spawn(move || drop(cancel));
        });
        let mut ready = Vec::new();
        queues.expire(now, &mut ready);
        assert_eq!(ready.len(), 3);
        assert!(ready[0].same_task(&first.task));
        assert!(ready[1].same_task(&second.task));
        assert!(ready[2].same_task(&third.task));
        assert!(ready.iter().all(|task| !task.timer_waiting()));
        assert!(later.task.timer_waiting());
        assert_eq!(queues.first(), Some(late));
        queues.expire(late, &mut ready);
        assert_eq!(ready.len(), 4);
        assert!(ready[3].same_task(&later.task));
        assert_eq!(queues.first(), None);
    }

    #[test]
    fn a_busy_timer_queue_does_not_block_registration_in_another() {
        let now = Instant::now();
        let queues = TimerQueues::new(2);
        let lock = queues.lanes[0].0.lock().unwrap();
        std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::channel();
            let queue = &queues;
            scope.spawn(move || {
                let (_reg, earlier) = queue.register_at(1, now, scheduler::idle_waiter());
                tx.send(earlier).unwrap();
            });
            let result = rx.recv_timeout(Duration::from_secs(5));
            drop(lock);
            assert!(result.unwrap());
        });
        assert_eq!(queues.first(), None);
    }

    #[test]
    fn an_expired_registration_can_drop_while_its_worker_queue_is_busy() {
        let queues = TimerQueues::new(2);
        let now = Instant::now();
        let (guard, _) = queues.register_at(1, now, scheduler::idle_waiter());
        let mut ready = Vec::new();
        queues.expire(now, &mut ready);
        assert_eq!(ready.len(), 1);
        let lock = queues.lanes[1].0.lock().unwrap();
        std::thread::scope(|scope| {
            let (done, result) = std::sync::mpsc::channel();
            scope.spawn(move || {
                drop(guard);
                done.send(()).unwrap();
            });
            let status = result.recv_timeout(Duration::from_secs(5));
            drop(lock);
            status.unwrap();
        });
    }

    #[test]
    fn only_an_earlier_timer_interrupts_the_poll() {
        let queue = Mutex::new(Timers::default());
        let now = Instant::now();
        let register = |ms| {
            TimerRegistration::new(
                &queue,
                now + Duration::from_millis(ms),
                scheduler::idle_waiter(),
            )
        };
        let (first, wake) = register(10);
        assert!(wake);
        let (_equal, wake) = register(10);
        assert!(!wake);
        let (_later, wake) = register(11);
        assert!(!wake);
        let (earlier, wake) = register(9);
        assert!(wake);
        drop(earlier);
        assert_eq!(queue.lock().unwrap().first(), Some(first.key.0));
    }

    #[test]
    fn cancelling_one_of_many_equal_deadlines_keeps_its_neighbors() {
        let queue = Mutex::new(Timers::default());
        let deadline = Instant::now();
        let mut registrations: Vec<_> = (0..4096)
            .map(|_| TimerRegistration::new(&queue, deadline, scheduler::idle_waiter()).0)
            .collect();
        drop(registrations.remove(121));
        let mut due = Vec::new();
        let mut locked = queue.lock().unwrap();
        assert!(locked.pending.keys().copied().eq(registrations.iter().map(|r| r.key)));
        locked.expire(deadline, &mut due);
        assert_eq!(due.len(), 4095);
        assert!(locked.pending.is_empty());
        assert!(registrations.iter().all(|r| !r.task.timer_waiting()));
    }

    #[test]
    fn completed_timer_cleanup_does_not_acquire_the_queue_lock() {
        let queue = Mutex::new(Timers::default());
        let now = Instant::now();
        let (registration, _) = TimerRegistration::new(&queue, now, scheduler::idle_waiter());
        let (later, _) = TimerRegistration::new(
            &queue,
            now + Duration::from_millis(1),
            scheduler::idle_waiter(),
        );
        let mut due = Vec::new();
        let mut locked = queue.lock().unwrap();
        locked.expire(now, &mut due);
        assert_eq!(due.len(), 1);
        assert!(later.task.timer_waiting());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                drop(registration);
                tx.send(()).unwrap();
            });
            let result = rx.recv_timeout(Duration::from_secs(5));
            drop(locked);
            result.expect("expired registration blocked on a busy timer queue");
        });
        drop(later);
        assert!(queue.lock().unwrap().pending.is_empty());
    }

    #[test]
    fn sleep_until_wakes_after_its_deadline() {
        // A task sleeps on the reactor timer and resumes only once the deadline has
        // passed (parking, not busy-waiting): the reactor fires the timer and unparks.
        let start = Instant::now();
        let r = block_on(Box::new(|| {
            sleep_until(Instant::now() + Duration::from_millis(40));
            imm(1)
        }));
        assert_eq!(of_imm(r), 1);
        assert!(
            start.elapsed() >= Duration::from_millis(35),
            "slept ~40ms, got {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn sleep_with_a_past_deadline_returns_immediately() {
        // A deadline already in the past does not register a timer or park.
        let r = block_on(Box::new(|| {
            sleep_until(Instant::now() - Duration::from_millis(10));
            imm(7)
        }));
        assert_eq!(of_imm(r), 7);
    }

    #[track_caller]
    fn sleep_case(case: &str) {
        use wait_timeout::ChildExt;

        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "reactor::tests::sleep_worker", "--nocapture"])
            .env("FAI_SLEEP_CASE", case)
            .env("FAI_WORKERS", "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let finished = child.wait_timeout(Duration::from_secs(15)).unwrap().is_some();
        if !finished {
            child.kill().unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            finished && output.status.success(),
            "{case}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn a_stale_wake_does_not_complete_a_sleep() {
        sleep_case("stale");
    }

    #[test]
    fn cancellation_before_sleep_is_sticky() {
        sleep_case("before");
    }

    #[test]
    fn cancellation_during_sleep_cleans_its_timer() {
        sleep_case("during");
    }

    #[test]
    fn maximum_sleep_duration_remains_cancellable() {
        sleep_case("maximum");
    }

    #[test]
    fn minimum_sleep_duration_is_zero_and_consumes_its_box() {
        sleep_case("minimum");
    }

    #[test]
    fn overflowing_deadlines_are_split_into_representable_intervals() {
        let now = Instant::now();
        let (interval, deadline) = representable_interval(now, Duration::MAX);
        assert!(!interval.is_zero());
        assert!(interval <= Duration::MAX);
        assert_eq!(now.checked_add(interval), Some(deadline));
    }

    #[test]
    fn sleep_worker() {
        let Ok(case) = std::env::var("FAI_SLEEP_CASE") else { return };
        let baseline = crate::live_count();
        match case.as_str() {
            "stale" => {
                let waited = block_on(Box::new(|| {
                    // Queue a real but unrelated wake before parking. The timer's
                    // deadline must still be met after this notification is used.
                    scheduler::unpark(scheduler::current_parked());
                    let start = Instant::now();
                    crate::fai_sleep(crate::make_int(60));
                    imm(i64::from(start.elapsed() >= Duration::from_millis(60)))
                }));
                assert_eq!(waited, imm(1), "an unrelated wake must not shorten a sleep");
            }
            "before" => {
                let gate = scheduler::channel(1);
                let task = scheduler::spawn(Box::new(move || {
                    assert_eq!(scheduler::chan_recv(&gate), None);
                    // Cancellation only queues one wake. Repeated teardown sleeps
                    // must observe the flag even after that wake is consumed.
                    for _ in 0..3 {
                        crate::fai_sleep(crate::make_int(60_000));
                    }
                    imm(0)
                }));
                scheduler::cancel_handle(&task);
                block_on(Box::new(move || scheduler::await_handle(&task)));
            }
            "during" | "maximum" => {
                let millis = if case == "maximum" { i64::MAX } else { 60_000 };
                let task = scheduler::spawn(Box::new(move || {
                    crate::fai_sleep(crate::make_int(millis));
                    assert!(scheduler::is_cancelled());
                    crate::fai_sleep(crate::make_int(millis));
                    imm(0)
                }));
                while reactor().timers.first().is_none() {
                    std::thread::yield_now();
                }
                scheduler::cancel_handle(&task);
                block_on(Box::new(move || scheduler::await_handle(&task)));
            }
            "minimum" => {
                block_on(Box::new(|| {
                    crate::fai_sleep(crate::make_int(i64::MIN));
                    crate::fai_sleep(crate::make_int(0));
                    imm(0)
                }));
            }
            _ => panic!("unknown sleep case"),
        }
        assert!(reactor().timers.first().is_none());
        assert_eq!(crate::live_count(), baseline);
    }

    #[test]
    fn many_concurrent_sleeps_multiplex_on_the_timer() {
        // Far more sleeping tasks than workers all park on the reactor timer at once
        // and fire around the same time, so the whole batch finishes in ~one sleep
        // duration rather than serializing — proving sleep parks (frees its worker)
        // rather than blocking one.
        let start = Instant::now();
        let r = block_on(Box::new(|| {
            let handles: Vec<_> = (0..300)
                .map(|_| {
                    crate::scheduler::spawn(Box::new(|| {
                        sleep_until(Instant::now() + Duration::from_millis(40));
                        imm(1)
                    }))
                })
                .collect();
            let mut sum = 0;
            for h in &handles {
                sum += of_imm(crate::scheduler::await_handle(h));
            }
            imm(sum)
        }));
        assert_eq!(of_imm(r), 300, "every sleeping task completed");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "sleeps multiplexed, took {:?}",
            start.elapsed()
        );
    }
}
