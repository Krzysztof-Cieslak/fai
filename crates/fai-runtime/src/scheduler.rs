//! The M:N green-thread scheduler that runs a Fai program's concurrent tasks.
//!
//! A **task** is a stackful coroutine whose body runs arbitrary
//! compiled Fai code. A fixed pool of **worker** OS threads runs tasks, pulling
//! from lock-free Chase-Lev work-stealing deques ([`crossbeam_deque`]) so a task
//! may migrate between workers. Suspension points (awaiting a task, or a blocked
//! channel send/recv) **park** the task — its worker is freed to run another —
//! and a later completion/space **wakes** it by re-queueing it; so many tasks
//! multiplex onto few threads (the M:N shape) and `await` never blocks a worker.
//!
//! Ownership & safety. A task is an `Arc<Task>` whose coroutine sits behind a
//! `Mutex<Execution>`; a worker holds that lock for the *duration* of a resume,
//! so a task can never be resumed on two workers at once and a wake that arrives
//! mid-run simply blocks until the running worker releases the lock. A parked task
//! is referenced only by the one synchronization object it waits on (a task handle
//! or a channel); waking moves it back into the run queue. The coroutine's stack
//! holds only `Send` data (Fai values are plain words; the runtime is thread-safe),
//! so the `!Send` coroutine is wrapped in a `Send` newtype with that justification.
//!
//! This module is self-contained and unit-tested against a Rust task body
//! (`Box<dyn FnOnce() -> Value>`). The `fai_*` C-ABI entry points wrap a Fai thunk
//! and expose the reference-counted `Task`/`Channel` handle values to Fai code; the
//! `Concurrency` capability's std module binds to them.

use std::cell::Cell;
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::task::Poll;
use std::time::Duration;

#[cfg(target_os = "linux")]
pub(crate) mod completed;
#[cfg(all(target_os = "linux", not(miri)))]
mod linux_stack;
#[cfg(target_os = "linux")]
mod progress;
#[cfg(all(not(windows), any(not(target_os = "linux"), miri)))]
use corosensei::stack::DefaultStack as TaskStack;
#[cfg(not(windows))]
use corosensei::{Coroutine, CoroutineResult, Yielder};
#[cfg(all(target_os = "linux", not(miri)))]
use linux_stack::TaskStack;
#[cfg(windows)]
#[path = "windows_coroutine.rs"]
mod windows_coroutine;
use crossbeam_deque::{Injector, Steal, Stealer, Worker as Deque};
#[cfg(windows)]
use windows_coroutine::{Coroutine, CoroutineResult, Yielder};

use crate::{Value, fai_dup};

/// Why a task yielded control back to its worker.
enum Suspend {
    /// Parked on a synchronization object; do not re-queue until woken.
    Park,
    /// Still runnable; the worker should transfer its reference to the queue.
    Runnable,
    /// The task used its input budget without blocking. Service the
    /// worker's pending I/O before requeueing the task.
    Poll,
}

/// An ordinary return finishes the task. A driver can instead return all
/// its state to the scheduler after registering a wait, freeing its stack.
#[cfg(windows)]
type TaskCoro = Coroutine<(), Suspend, Option<Driver>>;
#[cfg(not(windows))]
type TaskCoro = Coroutine<(), Suspend, Option<Driver>, TaskStack>;

struct Driver {
    step: Box<dyn FnMut() -> Poll<()> + Send>,
    nursery: Arc<Nursery>,
}

enum Start {
    Once { body: Box<dyn FnOnce() -> Value + Send>, done: Box<dyn FnOnce(Value) + Send> },
    Driver(Driver),
}

/// A `Send` wrapper over the `!Send` coroutine.
///
/// SAFETY: a task's coroutine stack holds only `Send` data — Fai values are plain
/// 64-bit words and every runtime entry point a task calls is thread-safe — so the
/// coroutine may be resumed on a different worker after parking (work-stealing
/// migration). Exclusive access is enforced by the task's `Mutex`, so the stack is
/// never touched by two threads at once.
struct SendCoro(TaskCoro);
unsafe impl Send for SendCoro {}

// A queued task needs only its entry and completion callbacks. The first
// worker to run it can use a stack returned since the task was queued.
enum Execution {
    Pending(Start),
    Started(SendCoro),
    Finished,
}

/// A green task. The execution lock serializes startup, resumes and retirement.
struct Task {
    coro: Mutex<Execution>,
    /// The coroutine's yielder, published by the coroutine on its first entry and
    /// read by [`run_task`] to re-establish the per-worker yielder before every
    /// resume. Stable for the coroutine's life (it lives at a fixed spot on the
    /// coroutine stack); null until the coroutine first runs. Storing it on the
    /// task — rather than relying on a thread-local write surviving the context
    /// switch — keeps the yielder correct when a task migrates between workers.
    yielder: AtomicPtr<Yielder<(), Suspend>>,
    /// Set once a task is cancelled and never cleared (sticky). A blocking operation
    /// checks it via [`is_cancelled`] at each park point and bails with a
    /// cancellation result; stickiness guarantees that any retried operation keeps
    /// failing, so the task unwinds (freeing its resources by reference counting)
    /// rather than resuming its work.
    cancelled: AtomicBool,
    cleanup_depth: AtomicUsize,
    /// A task can park on only one channel at a time. Either the notifier
    /// claims this registration under the channel lock, or the resumed task
    /// removes it under that lock before it can start another wait.
    channel_waiting: AtomicBool,
    /// A task owns at most one sleep registration. The reactor clears this
    /// before scheduling it, so ordinary completion needs no queue lookup.
    timer_waiting: AtomicBool,
    // A task may have only one outstanding nonblocking send. Completion
    // travels with the task even if a different worker resumes it.
    #[cfg(target_os = "linux")]
    send_result: std::sync::atomic::AtomicI32,
    /// The tasks this one spawned (weakly held, pruned on use), forming the
    /// cancellation tree: cancelling a task cancels its whole descendant subtree, so
    /// a timeout or a server shutdown tears down everything the cancelled work
    /// started.
    children: Mutex<Children>,
}

/// Cancellation keeps weak links so a finished child releases its coroutine
/// and result immediately. Prune in batches: scanning every live sibling on
/// each spawn makes creating a large group quadratic.
#[derive(Default)]
struct Children {
    tasks: Vec<Weak<Task>>,
    prune_at: usize,
    #[cfg(test)]
    examined: usize,
}

impl Children {
    fn register(&mut self, child: &Arc<Task>) {
        if self.tasks.len() >= self.prune_at {
            self.prune();
        }
        self.tasks.push(Arc::downgrade(child));
    }

    fn prune(&mut self) {
        #[cfg(test)]
        {
            self.examined += self.tasks.len();
        }
        self.tasks.retain(|w| w.strong_count() != 0);
        // At least half the next scan's entries will be new. Recompute from
        // survivors so a short-lived workload has a bounded list of weak links.
        self.prune_at = self.tasks.len().saturating_mul(2).max(8);
    }

    fn snapshot(&mut self) -> Vec<Arc<Task>> {
        self.prune();
        self.tasks.iter().filter_map(Weak::upgrade).collect()
    }
}

thread_local! {
    /// The currently running task on this worker, set by [`run_task`] before each
    /// resume so a suspension point can re-queue *itself* when woken.
    static CURRENT_TASK: Cell<*const Task> = const { Cell::new(std::ptr::null()) };
    /// The current coroutine's yielder on this worker, set by [`run_task`] before
    /// each resume (from the task's published yielder) and the coroutine itself on
    /// first entry. The worker cannot know it independently — it lives on the
    /// coroutine's stack — so it is republished per resume rather than carried in
    /// the thread-local across a context switch (a write across the switch is not
    /// reliable, and a task migrates between workers).
    static CURRENT_YIELDER: Cell<*const Yielder<(), Suspend>> =
        const { Cell::new(std::ptr::null()) };
}

// Load the values inside an out-of-line call. An inlined TLS access can let LLVM
// hoist the Cell's address out of a retry loop; after a coroutine migrates, that
// address belongs to the previous worker. A loaded task/yielder pointer is stable
// for the coroutine, but a pointer into a worker's TLS must not cross a suspend.
#[inline(never)]
fn current_task_ptr() -> *const Task {
    CURRENT_TASK.with(Cell::get)
}

#[inline(never)]
fn current_yielder_ptr() -> *const Yielder<(), Suspend> {
    CURRENT_YIELDER.with(Cell::get)
}

/// Suspends the current task with `reason`. The per-worker yielder is
/// re-established by [`run_task`] from the task on the next resume, so this does
/// not depend on a thread-local write surviving the context switch (which a task
/// migrating between workers would otherwise lose).
fn suspend_current(reason: Suspend) {
    let yielder = current_yielder_ptr();
    debug_assert!(!yielder.is_null(), "suspended outside a task");
    // SAFETY: `yielder` points at the running coroutine's yielder, valid for the
    // coroutine's whole life and stable across resumes (it lives on the coroutine
    // stack; `resume` refreshes its parent link).
    unsafe { (*yielder).suspend(reason) };
}

/// Whether the calling OS thread is currently running a task (a scheduler
/// worker, mid-resume). A host operation uses this to decide whether it may park
/// the caller (offloading blocking work) or must run inline — a program that
/// never uses concurrency calls host operations outside any task, with no
/// scheduler to park on.
pub fn in_task() -> bool {
    !current_task_ptr().is_null()
}

/// An opaque handle to a parked task, held by whatever it is waiting on (e.g. the
/// network reactor) so it can be re-queued when ready. Created by
/// [`current_parked`] inside a task and consumed by [`unpark`] from any thread.
pub struct Parked(Arc<Task>);

impl Parked {
    /// Observe a parked sender's cancellation state on the worker
    /// servicing its deadline, including any active cleanup mask.
    #[cfg(target_os = "linux")]
    pub(crate) fn cancelled_for_write(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
            && self.0.cleanup_depth.load(Ordering::Acquire) == 0
    }

    #[cfg(test)]
    pub(crate) fn same_task(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn complete_send(self, result: i32) -> Self {
        self.0.send_result.store(result, Ordering::Release);
        self
    }

    /// The queue keeps its own reference until expiry or cancellation.
    pub(crate) fn arm_timer(&self) -> Self {
        debug_assert!(!self.timer_waiting());
        self.0.timer_waiting.store(true, Ordering::Relaxed);
        Self(Arc::clone(&self.0))
    }

    /// Only a pending registration needs to re-enter the timer queue.
    pub(crate) fn timer_waiting(&self) -> bool {
        self.0.timer_waiting.load(Ordering::Acquire)
    }

    /// Clear under the queue lock, before handing off the wake.
    pub(crate) fn disarm_timer(&self) {
        self.0.timer_waiting.store(false, Ordering::Release);
    }

    /// Whether this registration belongs to the currently executing task.
    /// Both references keep the task alive, including across worker migration.
    pub(crate) fn is_current(&self) -> bool {
        std::ptr::eq(Arc::as_ptr(&self.0), current_task_ptr())
    }
}

/// Captures the currently running task so an external waker (the reactor) can
/// re-queue it. Must be called inside a task (see [`in_task`]). Pair it with a
/// later [`park`] — register the [`Parked`] with the waiter, release the waiter's
/// lock, then `park`; a wake that races ahead is safe (the task is queued once and
/// resumes after it yields).
pub fn current_parked() -> Parked {
    Parked(current_task())
}

/// Suspends the current task until it is [`unpark`]ed. Must be called inside a
/// task, after registering its [`Parked`] handle with the object it waits on.
pub fn park() {
    suspend_current(Suspend::Park);
}

/// Clear any prior result before making a new packet available to a sender.
#[cfg(target_os = "linux")]
pub(crate) fn begin_send() {
    let task = current_task_ptr();
    // SAFETY: the currently running task is live. The queued
    // packet owns a Parked reference until it publishes the completion.
    let status = unsafe { &(*task).send_result };
    // Set before yielding to the local sender, or while the deadline
    // queue is locked, before another worker can claim the packet.
    status.store(i32::MIN, Ordering::Relaxed);
}

/// An unrelated wake, including cancellation, cannot retire a packet.
#[cfg(target_os = "linux")]
pub(crate) fn send_result() -> Option<i32> {
    // SAFETY: the current invocation retains a live task throughout.
    let result = unsafe { (*current_task_ptr()).send_result.load(Ordering::Acquire) };
    (result != i32::MIN).then_some(result)
}

/// Park until the issuing worker has collected the send result.
#[cfg(target_os = "linux")]
pub(crate) fn finish_send() -> i32 {
    begin_send();
    loop {
        park();
        if let Some(value) = send_result() {
            return value;
        }
    }
}

/// Re-queues a parked task (from any thread). Idempotent against a racing
/// self-park: the task runs once when next scheduled.
pub fn unpark(parked: Parked) {
    schedule(parked.0);
}

/// Publish a poll's ready tasks together. Active workers can pick up work
/// immediately, and sleeping workers need only one notification decision.
pub(crate) fn unpark_many(tasks: impl Iterator<Item = Parked>) {
    let _ = publish_ready(tasks, false);
}

// An unreserved idle poller can take the first ready task directly. If
// shared work already exists, join it in order and let the poller take
// the older work. Either way the poller can serve one task itself.
pub(crate) fn publish_ready(
    mut tasks: impl Iterator<Item = Parked>,
    available: bool,
) -> Option<Parked> {
    let first = tasks.next()?;
    let sched = scheduler();
    let (picked, count) = post_ready(&sched.injector, first.0, tasks.map(|task| task.0), available);
    if count != 0 {
        notify(sched, count);
    }
    picked.map(Parked)
}

fn post_ready<T>(
    shared: &Injector<T>,
    first: T,
    rest: impl Iterator<Item = T>,
    available: bool,
) -> (Option<T>, usize) {
    let picked = if available && shared.is_empty() {
        Some(first)
    } else {
        shared.push(first);
        None
    };
    let mut count = usize::from(!available);
    for task in rest {
        shared.push(task);
        count += 1;
    }
    (picked, count)
}

/// The currently running task (for a suspension point to re-queue itself).
fn current_task() -> Arc<Task> {
    let p = current_task_ptr();
    debug_assert!(!p.is_null(), "no current task");
    // SAFETY: `p` was set from an `Arc<Task>` that the worker keeps alive across the
    // resume; cloning the `Arc` takes a fresh owned reference.
    unsafe {
        Arc::increment_strong_count(p);
        Arc::from_raw(p)
    }
}

/// The currently running task, or `None` outside any task (e.g. the root spawn from
/// [`block_on`], which runs on the calling OS thread before any task exists).
fn current_task_opt() -> Option<Arc<Task>> {
    let p = current_task_ptr();
    if p.is_null() {
        return None;
    }
    // SAFETY: as in `current_task` — `p` is a live `Task` the worker keeps alive.
    Some(unsafe {
        Arc::increment_strong_count(p);
        Arc::from_raw(p)
    })
}

/// The `Result` error string a blocking operation returns when its task has been
/// cancelled. A distinguished, documented sentinel so cancellation is recognizable;
/// stickiness means a cancelled task keeps receiving it from every blocking call.
pub const CANCELLED_MESSAGE: &str = "operation cancelled";

/// Whether the current task has been cancelled. A blocking operation checks this at
/// each park point and returns a cancellation result instead of resuming its work.
/// False outside any task.
pub fn is_cancelled() -> bool {
    let p = current_task_ptr();
    // SAFETY: `p`, when non-null, is the live current `Task`.
    !p.is_null()
        && unsafe {
            (*p).cancelled.load(Ordering::Acquire)
                && (*p).cleanup_depth.load(Ordering::Acquire) == 0
        }
}

/// A task cancellation observation that can safely travel to a blocking worker.
/// It retains the task rather than a worker-local cell across suspension.
#[derive(Clone)]
pub(crate) struct CancellationProbe(Option<Arc<Task>>);

impl CancellationProbe {
    /// Observe the original task, including from its off-worker blocking operation.
    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.as_ref().is_some_and(|task| {
            task.cancelled.load(Ordering::Acquire)
                && task.cleanup_depth.load(Ordering::Acquire) == 0
        })
    }
}

/// Capture the current task's cancellation state without retaining TLS addresses.
pub(crate) fn cancellation_probe() -> CancellationProbe {
    CancellationProbe(current_task_opt())
}

/// Cancels `task` and its whole descendant subtree: sets the sticky cancelled flag
/// and re-queues the task so it observes the flag at its next park point and
/// unwinds. Idempotent (a task is cancelled at most once). Propagating to children
/// first means a parent's teardown reaches every task it started.
fn cancel_task(task: &Arc<Task>) {
    if task.cancelled.swap(true, Ordering::AcqRel) {
        return; // already cancelled (and its subtree already visited)
    }
    if task.cleanup_depth.load(Ordering::Acquire) != 0 {
        return;
    }
    cancel_children(task);
    schedule(Arc::clone(task));
}

fn cancel_children(task: &Arc<Task>) {
    // Snapshot live children (pruning dead weak refs), then cancel them outside the
    // lock so the recursion never holds a `children` lock across another task's.
    let kids = task.children.lock().expect("task children").snapshot();
    for kid in &kids {
        cancel_task(kid);
    }
    // Wake the task (if parked) so its retry loop re-checks the flag. A racing
    // legitimate wake is harmless: the task is queued, runs once, and a stale extra
    // schedule finds a finished or re-parking task.
}

/// Registers `child` under the current task (if any) for the cancellation tree, and
/// — if the parent is already cancelled — cancels the child immediately so a task
/// spawned during teardown cannot escape it.
fn register_child(child: &Arc<Task>) {
    if let Some(parent) = current_task_opt() {
        parent.children.lock().expect("task children").register(child);
        if parent.cancelled.load(Ordering::Acquire)
            && parent.cleanup_depth.load(Ordering::Acquire) == 0
        {
            cancel_task(child);
        }
    }
}

// ---------------------------------------------------------------------------
// The global scheduler.
// ---------------------------------------------------------------------------

/// Finished stacks can move from any worker to the next task to start. Keep
/// their guard pages and bound the shared supply of idle mappings.
#[cfg(not(windows))]
const SPARE_STACKS: usize = 32;

#[derive(Default)]
struct Activity {
    live: usize,
    #[cfg(not(windows))]
    spares: Vec<TaskStack>,
}

impl Activity {
    fn recycle(&mut self, completed: SendCoro) {
        #[cfg(not(windows))]
        if self.live > 1 && self.spares.len() < SPARE_STACKS {
            self.spares.push(completed.0.into_stack());
        } else {
            drop(completed);
            if self.live == 1 {
                self.spares.clear();
            }
        }
        #[cfg(windows)]
        drop(completed);
    }

    fn finish(&mut self, completed: SendCoro) {
        self.recycle(completed);
        self.live -= 1;
    }
}

// A busy Linux reader can return and reacquire a stack for every reply.
// Keep one on its worker so these transitions need no pool-wide lock.
// Only the last task can take another worker's stack, to release all
// reservations before reporting quiescence. Peers can observe the turn
// counter without touching the stack or acquiring its lock.
#[cfg(target_os = "linux")]
#[derive(Default)]
#[repr(align(64))]
struct WorkerSlot {
    stack: Mutex<Option<TaskStack>>,
    turn: AtomicUsize,
}

#[cfg(target_os = "linux")]
impl WorkerSlot {
    fn take(&self) -> Option<TaskStack> {
        self.stack.lock().expect("driver stack").take()
    }

    fn put(&self, completed: SendCoro) -> Option<SendCoro> {
        let mut slot = self.stack.lock().expect("driver stack");
        if slot.is_some() {
            return Some(completed);
        }
        *slot = Some(completed.0.into_stack());
        None
    }
}

// Concurrent waits on one epoll descriptor compete inside the kernel.
// Leave a second observer available while the first delivers a batch.
const MAX_POLLERS: usize = 2;

#[derive(Debug, PartialEq, Eq)]
enum Wake {
    None,
    Condition,
    Poll,
}

#[derive(Default)]
struct Idle {
    sleeping: usize,
    // A notified condition waiter still counts as sleeping until it
    // reacquires the idle lock. Any return can take over that wake.
    notified: bool,
    polling: usize,
    // Each wake is a request for one more worker. The kernel can
    // coalesce multiple writes to the same waker into a single edge.
    requested: usize,
}

impl Idle {
    // On a shared selector, wake one worker at a time. Whoever returns
    // checks for more work before entering an arbitrary callback.
    fn request_worker(&mut self) -> Wake {
        if self.notified || self.requested != 0 {
            Wake::None
        } else if self.sleeping != 0 {
            self.notified = true;
            Wake::Condition
        } else if self.reserve(1) {
            Wake::Poll
        } else {
            Wake::None
        }
    }

    fn replace_poller(&mut self, signal: &Condvar) {
        if self.polling == 0 && self.request_worker() == Wake::Condition {
            signal.notify_one();
        }
    }

    fn leave_condition(&mut self) {
        self.sleeping -= 1;
        self.notified = false;
    }

    fn reserve(&mut self, count: usize) -> bool {
        let old = self.requested;
        self.requested = self.polling.min(old.saturating_add(count));
        old == 0 && self.requested != 0
    }

    fn leave_poll(&mut self, blocked: bool) -> (bool, bool) {
        let available = blocked && self.requested == 0;
        if blocked {
            self.polling -= 1;
            self.requested = self.requested.saturating_sub(1);
        }
        debug_assert!(self.requested <= self.polling);
        (available, self.requested != 0)
    }

    fn fully_parked(&self, workers: usize) -> bool {
        self.sleeping + self.polling == workers
    }
}

struct Scheduler {
    injector: Injector<Arc<Task>>,
    stealers: Vec<Stealer<Arc<Task>>>,
    pages: Vec<OnceLock<crate::large_pages::Spares>>,
    #[cfg(target_os = "linux")]
    worker_slots: OnceLock<Box<[WorkerSlot]>>,
    /// Register both kinds of sleep under the final work-check lock.
    idle: Mutex<Idle>,
    signal: Condvar,
    shutdown: AtomicBool,
    /// The number of live tasks (created but not yet fully finished, including all
    /// of a finished task's cleanup). [`block_on`] waits for this to reach zero so
    /// the heap is quiescent before its caller (a program's exit-time leak check)
    /// observes it — a task's final drops run on its worker *after* the awaiter is
    /// woken, so waiting only for the root's completion would race that cleanup.
    active: Mutex<Activity>,
    quiescent: Condvar,
}

impl Scheduler {
    fn shared_work(&self) -> bool {
        #[cfg(target_os = "linux")]
        if completed::pending() {
            return true;
        }
        !self.injector.is_empty()
    }

    fn work_visible(&self) -> bool {
        self.shared_work() || self.stealers.iter().any(|queue| !queue.is_empty())
    }

    // Any task can hold a stolen batch, including before a reader has
    // returned its first stack. The two uses initialize the same slots.
    #[cfg(target_os = "linux")]
    fn slots(&self) -> &[WorkerSlot] {
        self.worker_slots
            .get_or_init(|| (0..self.stealers.len()).map(|_| WorkerSlot::default()).collect())
    }

    fn recycle_driver(&self, completed: SendCoro) {
        #[cfg(target_os = "linux")]
        let completed = if self.stealers.len() > 1
            && let Some(id) = WORKER_INDEX.get()
        {
            let Some(overflow) = self.slots()[id].put(completed) else { return };
            overflow
        } else {
            completed
        };
        // Release the slot lock before acquiring the activity lock.
        self.active.lock().expect("active lock").recycle(completed);
    }

    #[cfg(not(windows))]
    fn take_stack(&self, _start: &Start) -> Option<TaskStack> {
        #[cfg(target_os = "linux")]
        if matches!(_start, Start::Driver(_))
            && let Some(slots) = self.worker_slots.get()
            && let Some(id) = WORKER_INDEX.get()
            && let Some(stack) = slots[id].take()
        {
            return Some(stack);
        }
        self.active.lock().expect("active lock").spares.pop()
    }
}

static SCHEDULER: OnceLock<Scheduler> = OnceLock::new();
static WORKERS_STARTED: std::sync::Once = std::sync::Once::new();
/// The per-worker deques, created with the scheduler (to take their stealers) and
/// handed to the worker threads when they start (a `Deque` is `!Sync`, so it must
/// be moved into its owning thread).
static PENDING_DEQUES: Mutex<Option<Vec<Deque<Arc<Task>>>>> = Mutex::new(None);

/// The number of worker threads: the `FAI_WORKERS` override, else the host's
/// available parallelism.
fn worker_count() -> usize {
    worker_count_from(std::env::var("FAI_WORKERS").ok().as_deref())
}

/// The worker count given an optional `FAI_WORKERS` value: the override when it
/// parses to a positive integer, otherwise the host's available parallelism
/// (which on Linux already honors the process's cgroup CPU quota and scheduler
/// affinity, so a containerized or pinned run scales to its CPU budget without any
/// extra probing here), and 1 if even that is unavailable. Pure, so the policy is
/// unit-tested without mutating the process environment.
fn worker_count_from(fai_workers: Option<&str>) -> usize {
    fai_workers
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

/// Builds the scheduler (queues + stealers), stashing the worker deques for the
/// worker threads to claim when they start.
fn build_scheduler() -> Scheduler {
    let n = worker_count();
    let deques: Vec<Deque<Arc<Task>>> = (0..n).map(|_| Deque::new_fifo()).collect();
    let stealers = deques.iter().map(Deque::stealer).collect();
    *PENDING_DEQUES.lock().expect("pending deques") = Some(deques);
    Scheduler {
        injector: Injector::new(),
        stealers,
        pages: (0..n).map(|_| OnceLock::new()).collect(),
        #[cfg(target_os = "linux")]
        worker_slots: OnceLock::new(),
        idle: Mutex::new(Idle::default()),
        signal: Condvar::new(),
        shutdown: AtomicBool::new(false),
        active: Mutex::new(Activity::default()),
        quiescent: Condvar::new(),
    }
}

/// Lazily starts the worker pool and returns the global scheduler. Idempotent: the
/// first caller (the program's first use of concurrency) builds it and spawns the
/// workers, which read the now-installed scheduler back through [`scheduler`].
fn scheduler() -> &'static Scheduler {
    let sched = SCHEDULER.get_or_init(build_scheduler);
    WORKERS_STARTED.call_once(|| {
        let deques = PENDING_DEQUES.lock().expect("pending deques").take().expect("deques present");
        for (id, deque) in deques.into_iter().enumerate() {
            std::thread::Builder::new()
                .name(format!("fai-worker-{id}"))
                .spawn(move || worker_loop(id, deque))
                .expect("spawn a scheduler worker");
        }
    });
    sched
}

/// Makes a task runnable: push it to the global queue and wake an idle worker.
fn schedule(task: Arc<Task>) {
    let sched = scheduler();
    sched.injector.push(task);
    notify(sched, 1);
}

fn notify(sched: &Scheduler, count: usize) {
    let worker = WORKER_INDEX.get().is_some();
    if count == 0 || (worker && sched.stealers.len() == 1) {
        return;
    }
    // Publish the queue change through the idle gate before checking for
    // a reactor. If a worker already decided to poll under this gate, its
    // waker is now visible to the submitting thread.
    let (waiting, wake) = {
        let mut idle = sched.idle.lock().expect("idle lock");
        if crate::reactor::shared_waits() {
            match idle.request_worker() {
                Wake::None => return,
                Wake::Condition => return sched.signal.notify_one(),
                Wake::Poll => (0, true),
            }
        } else {
            (idle.sleeping, idle.reserve(count))
        }
    };
    if waiting > 1 && count >= waiting {
        sched.signal.notify_all();
    } else {
        for _ in 0..count.min(waiting) {
            sched.signal.notify_one();
        }
    }
    if wake {
        crate::reactor::wake_worker_poll();
    }
}

/// Register a blocking poll or return to the work search. The final queue
/// check and both kinds of wait use the same gate as task publication.
pub(crate) fn begin_poll() -> bool {
    let sched = scheduler();
    let mut idle = sched.idle.lock().expect("idle lock");
    if sched.work_visible() || sched.shutdown.load(Ordering::Acquire) {
        return false;
    }
    if idle.polling >= MAX_POLLERS {
        debug_assert!(crate::reactor::shared_waits());
        idle.sleeping += 1;
        let mut idle = sched.signal.wait(idle).expect("idle wait");
        idle.leave_condition();
        // The last observer may have left for a callback while we slept.
        idle.replace_poller(&sched.signal);
        return false;
    }
    idle.polling += 1;
    true
}

/// An interrupted wait can serve a submission too. Forward any outstanding
/// wake before taking work, including when a busy poll consumed the edge.
pub(crate) fn poll_returned(blocked: bool) -> bool {
    let sched = scheduler();
    let (available, forward) = {
        let mut idle = sched.idle.lock().expect("idle lock");
        let result = idle.leave_poll(blocked);
        if blocked {
            idle.replace_poller(&sched.signal);
        }
        result
    };
    if forward {
        crate::reactor::wake_worker_poll();
    }
    available
}

pub(crate) fn worker_is_polling() -> bool {
    scheduler().idle.lock().expect("idle lock").polling != 0
}

/// Let workers that went to sleep before the first network operation
/// join the shared selector, even if no application work is submitted.
pub(crate) fn poll_installed() {
    let sched = scheduler();
    let idle = sched.idle.lock().expect("idle lock");
    if idle.sleeping > 0 {
        sched.signal.notify_all();
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn settled_pollers() -> Option<usize> {
    let sched = scheduler();
    let idle = sched.idle.lock().unwrap();
    (idle.fully_parked(sched.stealers.len())
        && idle.requested == 0
        && !idle.notified
        && UNTIL_NOTIFIED.load(Ordering::Relaxed) == 0)
        .then_some(idle.polling)
}

#[cfg(all(test, target_os = "linux"))]
static UNTIL_NOTIFIED: AtomicUsize = AtomicUsize::new(0);

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn all_in_unbounded_wait() -> bool {
    let sched = scheduler();
    let _guard = sched.idle.lock().unwrap();
    UNTIL_NOTIFIED.load(Ordering::Relaxed) == sched.stealers.len()
}

thread_local! {
    static WORKER_INDEX: Cell<Option<usize>> = const { Cell::new(None) };
    // Each worker clears this hint at every resume. It owns no socket or
    // task reference and cannot follow a task onto another worker.
    static TCP_WRITE: Cell<Option<usize>> = const { Cell::new(None) };
    // Only probes in the current uninterrupted task turn count.
    static TCP_READS: Cell<usize> = const { Cell::new(0) };
}

/// Whether networking can be driven by the sole scheduler worker while idle.
pub(crate) fn has_single_worker() -> bool {
    SCHEDULER.get().is_some_and(|scheduler| scheduler.stealers.len() == 1)
}

/// Size of the installed pool, or one when running inline.
pub(crate) fn pool_size() -> usize {
    SCHEDULER.get().map_or(1, |sched| sched.stealers.len())
}

pub(crate) fn timer_queue_count() -> usize {
    pool_size().min(32)
}

// Read the current worker outside the caller's frame. A task can migrate
// while suspended, so the thread-local address cannot survive a wait.
#[inline(never)]
pub(crate) fn worker_index() -> usize {
    WORKER_INDEX.get().unwrap_or(0)
}

// A cache belongs to a worker. No reference to it survives a suspension.
#[inline(never)]
pub(crate) fn page_spares() -> Option<&'static crate::large_pages::Spares> {
    let id = WORKER_INDEX.get()?;
    if !in_task() {
        return None;
    }
    Some(SCHEDULER.get()?.pages[id].get_or_init(Default::default))
}

/// Check the registration under the same gate as an external submission.
#[cfg(test)]
pub(crate) fn all_workers_waiting() -> bool {
    let sched = scheduler();
    sched.idle.lock().unwrap().fully_parked(sched.stealers.len())
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn cached_driver_stacks() -> Option<usize> {
    let slots = scheduler().worker_slots.get()?;
    Some(slots.iter().filter(|slot| slot.stack.lock().unwrap().is_some()).count())
}

/// Remember a completed, nonempty TCP write for this task's current turn.
#[inline(never)]
pub(crate) fn note_tcp_write(token: usize) {
    TCP_WRITE.set(Some(token));
}

/// On a busy worker, a peer may still be responding to our write. Let
/// already-runnable tasks run before the first receive attempt. The hint is
/// single-use; the socket must still be probed before any readiness wait.
#[inline(never)]
pub(crate) fn before_tcp_read(token: usize) {
    let replied = TCP_WRITE.take() == Some(token);
    // A peer can supply input indefinitely. Even with an empty runnable
    // queue, other tasks can be waiting for this worker to submit writes,
    // deliver socket events or expire timers.
    let reads = TCP_READS.get() + 1;
    let reason = if reads == POLL_INTERVAL {
        TCP_READS.set(0);
        Suspend::Poll
    } else if replied && more_runnable() {
        Suspend::Runnable
    } else {
        TCP_READS.set(reads);
        return;
    };
    if in_task() && !is_cancelled() {
        suspend_current(reason);
    }
}

/// Whether another task could use this worker before the next socket probe.
#[inline(never)]
pub(crate) fn more_runnable() -> bool {
    let Some(id) = WORKER_INDEX.get() else { return false };
    let sched = scheduler();
    !sched.stealers[id].is_empty() || sched.shared_work()
}

const POLL_INTERVAL: usize = 64;

// A chain of voluntary handoffs can keep the queue busy without a single
// failed read. Check readiness sooner then, so a parked peer gets its turn.
fn poll_due(resumed: usize, handoff: bool) -> bool {
    resumed >= POLL_INTERVAL || (handoff && resumed >= 16)
}

/// A worker thread: run tasks until shutdown, stealing when its own queue is empty.
fn worker_loop(id: usize, local: Deque<Arc<Task>>) {
    WORKER_INDEX.set(Some(id));
    let sched = scheduler();
    let single_worker = sched.stealers.len() == 1;
    let mut resumed = 0;
    let mut from_wait = false;
    let mut picked = None;
    #[cfg(target_os = "linux")]
    let mut progress = progress::Watch::new(id);
    #[cfg(target_os = "linux")]
    let mut packet_tick = 0usize;
    #[cfg(target_os = "linux")]
    let mut turns = 0;
    loop {
        if sched.shutdown.load(Ordering::Acquire) {
            return;
        }
        match picked.take().or_else(|| find_task(sched, &local)) {
            Some(task) => {
                if from_wait {
                    from_wait = false;
                    // Another worker may still be in a wait that predates
                    // the earliest timer. Before running arbitrary code,
                    // let it recompute its timeout.
                    crate::reactor::handoff_timeout();
                    // A single notification can cover several submissions.
                    // Pass on any remaining work before a callback can hold
                    // this worker, even when only a peer's FIFO has tasks.
                    if sched.work_visible() {
                        notify(sched, 1);
                    }
                }
                TCP_WRITE.set(None);
                TCP_READS.set(0);
                #[cfg(target_os = "linux")]
                crate::reactor::small_writes::reset();
                let handoff = run_task(&task);
                #[cfg(target_os = "linux")]
                {
                    packet_tick = packet_tick.wrapping_add(1);
                    if packet_tick.is_multiple_of(16) {
                        crate::reactor::timer_packets::service(id, packet_tick / 16, false);
                    }
                }
                if handoff {
                    // Join the tail of the shared queue. A worker is still
                    // active and the number of runnable tasks has not grown.
                    sched.injector.push(task);
                    if !local.is_empty() && crate::reactor::shared_waits() {
                        notify(sched, 1);
                    }
                }
                #[cfg(target_os = "linux")]
                let handoff = {
                    turns += 1;
                    if turns == crate::reactor::small_writes::BATCH {
                        turns = 0;
                        crate::reactor::small_writes::flush() || handoff
                    } else {
                        handoff
                    }
                };
                if single_worker || cfg!(target_os = "linux") {
                    resumed += 1;
                    if poll_due(resumed, single_worker && handoff) {
                        // A runnable queue need not become empty. Give ready I/O
                        // and expired timers a turn without waiting for idle.
                        crate::reactor::poll_ready();
                        #[cfg(target_os = "linux")]
                        if crate::reactor::shared_waits() {
                            progress.check(sched);
                        }
                        resumed = 0;
                    }
                }
            }
            None => {
                #[cfg(target_os = "linux")]
                if crate::reactor::small_writes::flush() {
                    turns = 0;
                    continue;
                }
                #[cfg(target_os = "linux")]
                if crate::reactor::timer_packets::service(id, 0, true) {
                    continue;
                }
                if let Some(pages) = sched.pages[id].get() {
                    pages.trim();
                }
                resumed = 0;
                if let crate::reactor::IdlePoll::Driven(next) = crate::reactor::poll_on_idle() {
                    picked = next.map(|task| task.0);
                    from_wait = !single_worker;
                    continue;
                }
                let mut guard = sched.idle.lock().expect("idle lock");
                if crate::reactor::shared_waits() {
                    continue;
                }
                if !sched.shared_work() && !sched.shutdown.load(Ordering::Acquire) {
                    guard.sleeping += 1;
                    // Recheck for a steal while peers are active. When all
                    // workers are parked only a new submission can add work.
                    let mut awake = if guard.fully_parked(sched.stealers.len()) {
                        #[cfg(all(test, target_os = "linux"))]
                        UNTIL_NOTIFIED.fetch_add(1, Ordering::Relaxed);
                        let next = sched.signal.wait(guard).expect("idle wait");
                        #[cfg(all(test, target_os = "linux"))]
                        UNTIL_NOTIFIED.fetch_sub(1, Ordering::Relaxed);
                        next
                    } else {
                        sched
                            .signal
                            .wait_timeout(guard, Duration::from_millis(1))
                            .expect("idle wait")
                            .0
                    };
                    awake.leave_condition();
                    // This wait can predate installation of the shared
                    // selector. Its wake now carries the same obligation.
                    from_wait = crate::reactor::shared_waits();
                    if from_wait {
                        awake.replace_poller(&sched.signal);
                    }
                }
            }
        }
    }
}

/// Finds a runnable task: the worker's own queue first, then the global injector,
/// then stealing from a sibling worker.
fn find_task(sched: &Scheduler, local: &Deque<Arc<Task>>) -> Option<Arc<Task>> {
    if let Some(t) = local.pop() {
        return Some(t);
    }
    loop {
        #[cfg(target_os = "linux")]
        let next = completed::take(sched, local);
        #[cfg(not(target_os = "linux"))]
        let next = sched.injector.steal_batch_and_pop(local);
        match next {
            Steal::Success(t) => {
                // The batch briefly left the injector before it became
                // stealable here. A poller may have checked both queues
                // in that interval. Publish the newly visible remainder.
                if !local.is_empty() && crate::reactor::shared_waits() {
                    notify(sched, local.len());
                }
                return Some(t);
            }
            Steal::Retry => continue,
            Steal::Empty => break,
        }
    }
    for stealer in &sched.stealers {
        loop {
            match stealer.steal() {
                Steal::Success(t) => return Some(t),
                Steal::Retry => continue,
                Steal::Empty => break,
            }
        }
    }
    None
}

/// Resumes a task once, holding its coroutine lock for the whole resume so it can
/// never run on two workers at once. A completed task drops its coroutine.
/// Returns true only when the worker should requeue the runnable task.
fn run_task(task: &Arc<Task>) -> bool {
    let mut guard = task.coro.lock().expect("task coro lock");
    if matches!(*guard, Execution::Pending(_)) {
        start_task(&mut guard);
    }
    let Execution::Started(coro) = &mut *guard else {
        return false; // already finished (a spurious wake)
    };
    let prev = CURRENT_TASK.with(|c| c.replace(Arc::as_ptr(task)));
    // Re-establish this worker's yielder for the (possibly migrated) task from its
    // published yielder — null before the coroutine's first run, when it sets its
    // own. Worker-side republication avoids depending on a thread-local write made
    // before a suspend still being visible after the task resumes elsewhere.
    let prev_yielder = CURRENT_YIELDER.with(|c| c.replace(task.yielder.load(Ordering::Relaxed)));
    let result = coro.0.resume(());
    CURRENT_YIELDER.with(|c| c.set(prev_yielder));
    CURRENT_TASK.with(|c| c.set(prev));
    match result {
        CoroutineResult::Yield(Suspend::Runnable) => return true,
        CoroutineResult::Yield(Suspend::Poll) => {
            drop(guard);
            #[cfg(target_os = "linux")]
            crate::reactor::small_writes::flush();
            crate::reactor::poll_ready();
            return true;
        }
        CoroutineResult::Yield(Suspend::Park) => {
            // Parked: the object it waits on holds an `Arc` and will re-queue it.
            // Keep the coroutine so the next resume continues it.
        }
        CoroutineResult::Return(next) => {
            // Only a returned coroutine has released all its stack frames.
            // An early wake cannot enter the next step until this lock is
            // released. No pointer to the completed stack may travel with it.
            let Execution::Started(completed) = std::mem::replace(&mut *guard, Execution::Finished)
            else {
                unreachable!("only a started coroutine can return")
            };
            if let Some(driver) = next {
                task.yielder.store(std::ptr::null_mut(), Ordering::Relaxed);
                scheduler().recycle_driver(completed);
                *guard = Execution::Pending(Start::Driver(driver));
                return false;
            }
            drop(guard);
            let sched = scheduler();
            let mut active = sched.active.lock().expect("active lock");
            active.finish(completed);
            if active.live == 0 {
                #[cfg(target_os = "linux")]
                if let Some(slots) = sched.worker_slots.get() {
                    for slot in slots {
                        drop(slot.take());
                    }
                }
                for cache in sched.pages.iter().filter_map(OnceLock::get) {
                    cache.trim();
                }
                sched.quiescent.notify_all();
            }
        }
    }
    false
}

// The task cannot be resumed again until this worker releases its lock.
// Even a cancelled task enters its body to observe cancellation and clean up.
fn start_task(slot: &mut Execution) {
    let Execution::Pending(start) = std::mem::replace(slot, Execution::Finished) else {
        unreachable!("only a pending task can start")
    };
    #[cfg(not(windows))]
    let spare = scheduler().take_stack(&start);
    let entry = move |yielder: &Yielder<(), Suspend>, ()| {
        let y = std::ptr::from_ref(yielder);
        CURRENT_YIELDER.with(|c| c.set(y));
        // Publish the yielder so `run_task` can re-establish it on later resumes
        // (which may be on a different worker). `run_task` set `CURRENT_TASK` to
        // this task before this first resume.
        let task = current_task_ptr();
        // SAFETY: `task` is the live `Task` this coroutine belongs to (set by
        // `run_task` before the resume that entered this body); it outlives the
        // resume, which holds an `Arc` to it.
        unsafe { (*task).yielder.store(y.cast_mut(), Ordering::Relaxed) };
        match start {
            Start::Once { body, done } => {
                done(body());
                None
            }
            Start::Driver(mut driver) => {
                if (driver.step)().is_pending() {
                    Some(driver)
                } else {
                    drop(driver.step);
                    driver.nursery.child_finished();
                    None
                }
            }
        }
    };
    #[cfg(not(windows))]
    let coro = {
        // Release the pool lock before reserving memory or touching the stack.
        let stack = spare.unwrap_or_else(|| {
            TaskStack::new(1024 * 1024)
                .unwrap_or_else(|_| crate::fai_panic("cannot allocate a task stack"))
        });
        Coroutine::with_stack(stack, entry)
    };
    #[cfg(windows)]
    let coro = Coroutine::new(entry);
    *slot = Execution::Started(SendCoro(coro));
}

/// Count a task before publication, including while it is waiting to start.
fn make_task(
    body: Box<dyn FnOnce() -> Value + Send>,
    on_done: Box<dyn FnOnce(Value) + Send>,
) -> Arc<Task> {
    pending_task(Start::Once { body, done: on_done })
}

fn pending_task(start: Start) -> Arc<Task> {
    scheduler().active.lock().expect("active lock").live += 1;
    Arc::new(Task {
        coro: Mutex::new(Execution::Pending(start)),
        yielder: AtomicPtr::new(std::ptr::null_mut()),
        cancelled: AtomicBool::new(false),
        cleanup_depth: AtomicUsize::new(0),
        channel_waiting: AtomicBool::new(false),
        timer_waiting: AtomicBool::new(false),
        #[cfg(target_os = "linux")]
        send_result: std::sync::atomic::AtomicI32::new(i32::MIN),
        children: Mutex::new(Children::default()),
    })
}

// ---------------------------------------------------------------------------
// The blocking-work pool (off-worker I/O).
// ---------------------------------------------------------------------------
//
// A host operation that blocks the OS thread — file I/O, a DNS lookup — must not
// run on a scheduler worker, or it would stall every task multiplexed onto that
// worker. Instead it runs on a separate pool of OS threads while its task parks,
// and the pool wakes the task when the work finishes. The pool grows lazily (a
// new thread only when every existing one is busy) up to a cap, so a program that
// does no blocking work spawns none.

/// A unit of blocking work: it performs the OS call and wakes its parked task.
type BlockingJob = Box<dyn FnOnce() + Send>;

struct BlockingPool {
    inner: Mutex<BlockingInner>,
    signal: Condvar,
}

struct BlockingInner {
    queue: VecDeque<BlockingJob>,
    /// Threads currently blocked waiting for a job (available to take new work).
    idle: usize,
    /// Threads spawned so far (idle or running).
    threads: usize,
}

static BLOCKING_POOL: OnceLock<BlockingPool> = OnceLock::new();

/// The maximum number of blocking-pool threads. Generous because these threads
/// spend their time blocked in OS calls (not consuming CPU); overridable with
/// `FAI_BLOCKING_THREADS`.
fn max_blocking_threads() -> usize {
    std::env::var("FAI_BLOCKING_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(512)
}

/// Submits a job to the blocking pool, spawning a fresh thread only when no idle
/// thread is available and the cap has not been reached (otherwise an existing
/// thread will pick the job up).
fn submit_blocking(job: BlockingJob) {
    let pool = BLOCKING_POOL.get_or_init(|| BlockingPool {
        inner: Mutex::new(BlockingInner { queue: VecDeque::new(), idle: 0, threads: 0 }),
        signal: Condvar::new(),
    });
    let mut inner = pool.inner.lock().expect("blocking pool lock");
    inner.queue.push_back(job);
    if inner.idle == 0 && inner.threads < max_blocking_threads() {
        inner.threads += 1;
        drop(inner);
        std::thread::Builder::new()
            .name("fai-blocking".to_owned())
            .spawn(|| blocking_worker_loop(pool))
            .expect("spawn a blocking-pool thread");
    } else {
        pool.signal.notify_one();
    }
}

/// A blocking-pool thread: take jobs and run them, waiting (counted idle) when the
/// queue is empty.
fn blocking_worker_loop(pool: &'static BlockingPool) {
    loop {
        let job = {
            let mut inner = pool.inner.lock().expect("blocking pool lock");
            loop {
                if let Some(job) = inner.queue.pop_front() {
                    break job;
                }
                inner.idle += 1;
                inner = pool.signal.wait(inner).expect("blocking pool wait");
                inner.idle -= 1;
            }
        };
        job();
    }
}

/// Runs blocking work `f` on the blocking pool, parking the current task until it
/// finishes, then returns its result. Must be called inside a task (see
/// [`in_task`]); the result is a plain Rust value built off-worker, so no Fai heap
/// allocation happens on the pool thread (the caller turns it into Fai values back
/// on its worker).
pub fn run_blocking<T: Send + 'static>(f: Box<dyn FnOnce() -> T + Send>) -> T {
    debug_assert!(in_task(), "run_blocking outside a task");
    let result: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
    let task = current_task();
    let slot = Arc::clone(&result);
    submit_blocking(Box::new(move || {
        let r = f();
        *slot.lock().expect("blocking result") = Some(r);
        // Wake the parked task. This may race ahead of the `suspend_current`
        // below; that is safe — the task is queued once and resumes after it
        // yields (its coroutine lock serializes the resume against this worker).
        schedule(task);
    }));
    // Park until the result is set. The off-worker job cannot be interrupted, so a
    // cancellation (or otherwise spurious) wake that arrives before the job finishes
    // re-parks rather than reading an absent result; the job's own wake then
    // delivers it. The caller observes the cancellation at its next park point.
    loop {
        suspend_current(Suspend::Park);
        if let Some(r) = result.lock().expect("blocking result").take() {
            return r;
        }
    }
}

// ---------------------------------------------------------------------------
// Task handles (spawn / await).
// ---------------------------------------------------------------------------

struct HandleState {
    done: bool,
    result: Value,
    awaiters: Vec<Arc<Task>>,
}

/// A handle to a spawned task's eventual result (`Task 'a` to Fai code).
pub struct Handle {
    state: Mutex<HandleState>,
    /// The task this handle was spawned for, so `cancel` can reach it from the Fai
    /// `Task` value. Weak — the task's lifetime is the run queue / its waiters, not
    /// the handle; a dead weak means the task already finished (nothing to cancel).
    task: Mutex<Weak<Task>>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        // The completed result is owned by the handle (awaiters duplicate it out),
        // so release it when the last reference to the handle goes away.
        let st = self.state.get_mut().expect("handle state");
        if st.done {
            crate::fai_drop(st.result);
        }
    }
}

/// Completes `handle` with `result`, waking every awaiting task.
fn complete(handle: &Arc<Handle>, result: Value) {
    let awaiters = {
        let mut st = handle.state.lock().expect("handle lock");
        st.done = true;
        st.result = result;
        std::mem::take(&mut st.awaiters)
    };
    for task in awaiters {
        schedule(task);
    }
}

/// Spawns `body` as a task, returning its handle. The scheduler starts lazily on
/// the first spawn.
pub fn spawn(body: Box<dyn FnOnce() -> Value + Send>) -> Arc<Handle> {
    spawn_tracked(body, None)
}

/// Registers structured work before it can run, keeping nursery completion
/// tracking separate from the public handle that owns a memoized result.
fn spawn_tracked(
    body: Box<dyn FnOnce() -> Value + Send>,
    nursery: Option<Arc<Nursery>>,
) -> Arc<Handle> {
    if let Some(nursery) = &nursery {
        nursery.state.lock().expect("nursery lock").live += 1;
    }
    let handle = Arc::new(Handle {
        state: Mutex::new(HandleState { done: false, result: 0, awaiters: Vec::new() }),
        task: Mutex::new(Weak::new()),
    });
    let done_handle = Arc::clone(&handle);
    let task = make_task(
        body,
        Box::new(move |result| {
            complete(&done_handle, result);
            // A discarded public handle must not leave its result owned by the
            // nursery. Release the task's handle before announcing completion.
            drop(done_handle);
            if let Some(nursery) = nursery {
                nursery.child_finished();
            }
        }),
    );
    // Publish the task on the handle (so `cancel` can reach it) and register it in
    // the cancellation tree (so a cancelled parent tears it down too).
    *handle.task.lock().expect("handle task") = Arc::downgrade(&task);
    register_child(&task);
    schedule(task);
    handle
}

/// Cancels the task behind `handle` (and its descendants), if it is still running.
/// A finished task's weak link is dead, so this is a no-op.
pub fn cancel_handle(handle: &Arc<Handle>) {
    let task = handle.task.lock().expect("handle task").upgrade();
    if let Some(task) = task {
        cancel_task(&task);
    }
}

/// Awaits a task's result from *within another task* (parks the caller until the
/// awaited task completes). The result is duplicated out, so the handle may be
/// awaited again. Must be called on a worker (inside a task).
pub fn await_handle(handle: &Arc<Handle>) -> Value {
    let mut registered = false;
    loop {
        {
            let mut st = handle.state.lock().expect("handle lock");
            if st.done {
                return fai_dup(st.result);
            }
            // Register once before parking (still under the lock), so a completion
            // that races us cannot be missed.
            if !registered {
                st.awaiters.push(current_task());
                registered = true;
            }
        }
        // Loop on wake: a spurious or cancellation wake re-checks `done` rather than
        // assuming completion. When the awaiter is cancelled, the awaited task (its
        // descendant in structured use) is cancelled too and so completes, ending
        // this loop with that task's (cancellation) result.
        suspend_current(Suspend::Park);
    }
}

/// Runs `body` as the program's root task and blocks the calling OS thread until
/// the scheduler is quiescent (every task created during the run has fully
/// finished, including its cleanup), then returns the root's result. Starts the
/// scheduler on first use. Waiting for quiescence — not merely the root's
/// completion — means the caller's exit-time leak check sees a settled heap.
pub fn block_on(body: Box<dyn FnOnce() -> Value + Send>) -> Value {
    block_on_cancellable(body, None)
}

/// Run a host-owned root with optional external cooperative cancellation. The
/// receiver is disconnected after normal completion; no monitor outlives it.
pub fn block_on_cancellable(
    body: Box<dyn FnOnce() -> Value + Send>,
    cancellation: Option<std::sync::mpsc::Receiver<()>>,
) -> Value {
    let handle = spawn(body);
    let monitor = cancellation.map(|receiver| {
        let target = Arc::downgrade(&handle);
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = done.clone();
        let thread = std::thread::spawn(move || {
            while !stopped.load(std::sync::atomic::Ordering::Acquire) {
                match receiver.recv_timeout(std::time::Duration::from_millis(10)) {
                    Ok(()) => {
                        if let Some(handle) = target.upgrade() {
                            cancel_handle(&handle);
                        }
                        break;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        });
        (done, thread)
    });
    let sched = scheduler();
    {
        let mut active = sched.active.lock().expect("active lock");
        while active.live != 0 {
            active = sched.quiescent.wait(active).expect("quiescent wait");
        }
    }
    // The root has finished (quiescence implies it), so its result is set; the
    // handle is still alive through `handle`, so the result is not yet released.
    let result = {
        let st = handle.state.lock().expect("handle lock");
        debug_assert!(st.done, "root not done at quiescence");
        fai_dup(st.result)
    };
    if let Some((done, thread)) = monitor {
        done.store(true, std::sync::atomic::Ordering::Release);
        let _ = thread.join();
    }
    result
}

// ---------------------------------------------------------------------------
// Nurseries (structured concurrency: spawned tasks join before the scope ends).
// ---------------------------------------------------------------------------

/// A structured-concurrency scope (`Nursery` to Fai code): the tasks spawned into
/// it are counted until completion and joined before the scope returns. Completed
/// results are owned only by their public task handles, not by the nursery.
pub struct Nursery {
    state: Mutex<NurseryState>,
}

#[derive(Default)]
struct NurseryState {
    live: usize,
    joiner: Option<Arc<Task>>,
}

impl Nursery {
    fn child_finished(&self) {
        let joiner = {
            let mut state = self.state.lock().expect("nursery lock");
            debug_assert!(state.live > 0, "finished unregistered child");
            state.live -= 1;
            if state.live == 0 { state.joiner.take() } else { None }
        };
        if let Some(joiner) = joiner {
            schedule(joiner);
        }
    }

    fn join(&self) {
        loop {
            let mut state = self.state.lock().expect("nursery lock");
            if state.live == 0 {
                state.joiner = None;
                return;
            }
            // The scope has one joining owner. Replace its registration after a
            // spurious/cancellation wake rather than accumulating duplicate wakes.
            state.joiner = Some(current_task());
            drop(state);
            suspend_current(Suspend::Park);
        }
    }
}

/// Opens a structured scope: runs `body` (given the nursery), then joins every task
/// spawned into the nursery before returning `body`'s result. A task not explicitly
/// awaited is still waited for here, so no task outlives the scope. Runs inside a
/// task (the joins park it).
pub fn scope(body: Box<dyn FnOnce(Arc<Nursery>) -> Value>) -> Value {
    let nursery = Arc::new(Nursery { state: Mutex::new(NurseryState::default()) });
    let result = body(Arc::clone(&nursery));
    // A child spawning into this nursery increments the count before its own
    // completion can decrement it, so joining includes newly registered work.
    nursery.join();
    result
}

/// Spawns `body` into `nursery` (registering it for the scope's join) and returns
/// its handle.
pub fn spawn_in(nursery: &Arc<Nursery>, body: Box<dyn FnOnce() -> Value + Send>) -> Arc<Handle> {
    spawn_tracked(body, Some(Arc::clone(nursery)))
}

/// Run successive callbacks as a single structured child. A pending step
/// registers a waiter before returning. Ordinary yields inside a step
/// retain its frames. A ready result completes the child.
pub(crate) fn spawn_driver(nursery: Value, step: impl FnMut() -> Poll<()> + Send + 'static) {
    let owner = Arc::clone(&nursery_of(nursery));
    crate::fai_drop(nursery);
    owner.state.lock().expect("nursery lock").live += 1;
    let task = pending_task(Start::Driver(Driver { step: Box::new(step), nursery: owner }));
    register_child(&task);
    schedule(task);
}

// ---------------------------------------------------------------------------
// Channels (bounded MPMC, parking on full/empty, with close).
// ---------------------------------------------------------------------------

struct ChanState {
    buf: VecDeque<Value>,
    closed: bool,
    recv_waiters: Vec<Arc<Task>>,
    send_waiters: Vec<Arc<Task>>,
    #[cfg(test)]
    registrations: usize,
}

#[derive(Clone, Copy)]
enum ChannelWaitKind {
    Send,
    Receive,
}

impl ChanState {
    fn waiters(&mut self, kind: ChannelWaitKind) -> &mut Vec<Arc<Task>> {
        match kind {
            ChannelWaitKind::Send => &mut self.send_waiters,
            ChannelWaitKind::Receive => &mut self.recv_waiters,
        }
    }
}

/// Takes one live registration under the channel lock, skipping cancelled tasks
/// even if they have not yet resumed to remove their own registration.
fn take_channel_waiter(waiters: &mut Vec<Arc<Task>>) -> Option<Arc<Task>> {
    while let Some(task) = waiters.pop() {
        if task.channel_waiting.swap(false, Ordering::AcqRel)
            && !(task.cancelled.load(Ordering::Acquire)
                && task.cleanup_depth.load(Ordering::Acquire) == 0)
        {
            return Some(task);
        }
    }
    None
}

/// Registers before releasing the readiness lock, then removes the registration
/// on every wake (including cancellation and spurious wakes). A normal notifier
/// already removed it, so that common case avoids scanning the remaining queue.
fn park_channel(chan: &Chan, mut state: MutexGuard<'_, ChanState>, kind: ChannelWaitKind) {
    let task = current_task();
    debug_assert!(!task.channel_waiting.load(Ordering::Relaxed));
    task.channel_waiting.store(true, Ordering::Relaxed);
    state.waiters(kind).push(Arc::clone(&task));
    #[cfg(test)]
    {
        state.registrations += 1;
    }
    drop(state);
    suspend_current(Suspend::Park);
    if task.channel_waiting.load(Ordering::Acquire)
        && task.channel_waiting.swap(false, Ordering::AcqRel)
    {
        chan.state
            .lock()
            .expect("chan lock")
            .waiters(kind)
            .retain(|entry| !Arc::ptr_eq(entry, &task));
    }
}

/// A bounded multi-producer/multi-consumer channel (`Channel 'a` to Fai code).
pub struct Chan {
    state: Mutex<ChanState>,
    capacity: usize,
}

impl Drop for Chan {
    fn drop(&mut self) {
        // Release any values still buffered when the last reference to the channel
        // is dropped (the channel owns them until received).
        let st = self.state.get_mut().expect("chan state");
        while let Some(v) = st.buf.pop_front() {
            crate::fai_drop(v);
        }
    }
}

/// Creates a channel with the given capacity (at least 1).
pub fn channel(capacity: usize) -> Arc<Chan> {
    Arc::new(Chan {
        state: Mutex::new(ChanState {
            buf: VecDeque::new(),
            closed: false,
            recv_waiters: Vec::new(),
            send_waiters: Vec::new(),
            #[cfg(test)]
            registrations: 0,
        }),
        capacity: capacity.max(1),
    })
}

/// Sends a value, parking the caller while the channel is full. Ownership of `v`
/// transfers into the channel. If the channel is closed, drops `v` and returns;
/// closing also releases senders already parked on a full channel. Must be called
/// inside a task when the operation may block.
pub fn chan_send(chan: &Arc<Chan>, v: Value) {
    loop {
        let mut st = chan.state.lock().expect("chan lock");
        if is_cancelled() {
            // Cancellation can race a notifier that already selected this task.
            // Pass a still-available slot to another sender before departing.
            let next = if !st.closed && st.buf.len() < chan.capacity {
                take_channel_waiter(&mut st.send_waiters)
            } else {
                None
            };
            drop(st);
            if let Some(next) = next {
                schedule(next);
            }
            crate::fai_drop(v);
            return;
        }
        if st.closed {
            drop(st);
            crate::fai_drop(v);
            return;
        }
        if st.buf.len() < chan.capacity {
            st.buf.push_back(v);
            let rx = take_channel_waiter(&mut st.recv_waiters);
            drop(st);
            // Wake one blocked receiver (outside the lock).
            if let Some(rx) = rx {
                schedule(rx);
            }
            return;
        }
        // Full: register as a send-waiter and park; retry after a receiver frees space.
        park_channel(chan, st, ChannelWaitKind::Send);
    }
}

/// Receives a value, parking the caller while the channel is empty. Returns `None`
/// once the channel is closed and drained. Must be called inside a task.
pub fn chan_recv(chan: &Arc<Chan>) -> Option<Value> {
    loop {
        let mut st = chan.state.lock().expect("chan lock");
        if is_cancelled() {
            // If a value arrived just before cancellation, its notification may
            // already belong to this task. Forward it while the value is ready.
            let next =
                if !st.buf.is_empty() { take_channel_waiter(&mut st.recv_waiters) } else { None };
            drop(st);
            if let Some(next) = next {
                schedule(next);
            }
            return None;
        }
        if let Some(v) = st.buf.pop_front() {
            let sx = take_channel_waiter(&mut st.send_waiters);
            drop(st);
            // Freed a slot: wake one blocked sender.
            if let Some(sx) = sx {
                schedule(sx);
            }
            return Some(v);
        }
        if st.closed {
            return None;
        }
        // Empty and open: register as a receive-waiter and park.
        park_channel(chan, st, ChannelWaitKind::Receive);
    }
}

// Claim the registrations before unlocking. After that, a task can resume on
// another wake and park on a different channel before we call `schedule`.
// The detached list owns only task references, with no further claim to make.
fn take_all_channel_waiters(waiters: &mut Vec<Arc<Task>>) -> Vec<Arc<Task>> {
    let mut tasks = std::mem::take(waiters);
    tasks.retain(|task| task.channel_waiting.swap(false, Ordering::AcqRel));
    tasks
}

/// Closes a channel: no more sends, and receivers drain then get `None`. Wakes all
/// blocked senders and receivers so they observe the close.
pub fn chan_close(chan: &Arc<Chan>) {
    let (receivers, senders) = {
        let mut st = chan.state.lock().expect("chan lock");
        st.closed = true;
        (
            take_all_channel_waiters(&mut st.recv_waiters),
            take_all_channel_waiters(&mut st.send_waiters),
        )
    };
    for task in receivers.into_iter().chain(senders) {
        schedule(task);
    }
}

// ---------------------------------------------------------------------------
// C-ABI entry points and the Fai `Task`/`Channel` handle representation.
// ---------------------------------------------------------------------------
//
// A handle is a Fai heap cell (KIND_TASK / KIND_CHANNEL) whose single slot stores
// a raw `Arc` pointer to scheduler state. The cell is reference-counted like any
// Fai value; when it dies, `free_obj` calls `drop_task_handle`/`drop_channel_handle`
// to release that `Arc`. Operations follow the runtime's uniform consume
// convention: each consumes its handle/value operands.

/// Wraps a task handle as a Fai `Task` value (a `KIND_TASK` cell owning the `Arc`).
fn task_handle_value(h: Arc<Handle>) -> Value {
    let raw = Arc::into_raw(h) as usize as i64;
    let p = crate::alloc_obj(crate::HEADER_SIZE + 8, std::ptr::addr_of!(crate::FAI_TASK_DESC));
    // SAFETY: `p` has room for the header and one slot.
    unsafe { crate::write_i64(p, crate::HANDLE_PTR_OFFSET, raw) };
    crate::from_obj(p)
}

/// Wraps a channel as a Fai `Channel` value (a `KIND_CHANNEL` cell owning the `Arc`).
fn channel_handle_value(c: Arc<Chan>) -> Value {
    let raw = Arc::into_raw(c) as usize as i64;
    let p = crate::alloc_obj(crate::HEADER_SIZE + 8, std::ptr::addr_of!(crate::FAI_CHANNEL_DESC));
    // SAFETY: `p` has room for the header and one slot.
    unsafe { crate::write_i64(p, crate::HANDLE_PTR_OFFSET, raw) };
    crate::from_obj(p)
}

/// Releases the `Arc<Handle>` a dead task cell owned (called by `free_obj`).
pub(crate) fn drop_task_handle(raw: i64) {
    // SAFETY: `raw` came from `Arc::into_raw` in `task_handle_value`.
    drop(unsafe { Arc::from_raw(raw as usize as *const Handle) });
}

/// Wraps a nursery as a Fai `Nursery` value (a `KIND_NURSERY` cell owning the `Arc`).
fn nursery_handle_value(n: Arc<Nursery>) -> Value {
    let raw = Arc::into_raw(n) as usize as i64;
    let p = crate::alloc_obj(crate::HEADER_SIZE + 8, std::ptr::addr_of!(crate::FAI_NURSERY_DESC));
    // SAFETY: `p` has room for the header and one slot.
    unsafe { crate::write_i64(p, crate::HANDLE_PTR_OFFSET, raw) };
    crate::from_obj(p)
}

/// Releases the `Arc<Chan>` a dead channel cell owned (called by `free_obj`).
pub(crate) fn drop_channel_handle(raw: i64) {
    // SAFETY: `raw` came from `Arc::into_raw` in `channel_handle_value`.
    drop(unsafe { Arc::from_raw(raw as usize as *const Chan) });
}

/// Releases the `Arc<Nursery>` a dead nursery cell owned (called by `free_obj`).
pub(crate) fn drop_nursery_handle(raw: i64) {
    // SAFETY: `raw` came from `Arc::into_raw` in `nursery_handle_value`.
    drop(unsafe { Arc::from_raw(raw as usize as *const Nursery) });
}

/// Borrows the `Arc<Nursery>` from a `Nursery` value without consuming a reference.
fn nursery_of(nursery: Value) -> ManuallyDrop<Arc<Nursery>> {
    // SAFETY: `nursery` is a live `KIND_NURSERY` cell whose slot holds the `Arc`.
    let raw = unsafe { crate::read_i64(crate::as_obj(nursery), crate::HANDLE_PTR_OFFSET) };
    ManuallyDrop::new(unsafe { Arc::from_raw(raw as usize as *const Nursery) })
}

/// Borrows the `Arc<Handle>` from a `Task` value without consuming a reference (the
/// reference stays owned by the cell, released when the cell is dropped).
fn handle_of(task: Value) -> ManuallyDrop<Arc<Handle>> {
    // SAFETY: `task` is a live `KIND_TASK` cell whose slot holds the `Arc` pointer.
    let raw = unsafe { crate::read_i64(crate::as_obj(task), crate::HANDLE_PTR_OFFSET) };
    ManuallyDrop::new(unsafe { Arc::from_raw(raw as usize as *const Handle) })
}

/// Borrows the `Arc<Chan>` from a `Channel` value without consuming a reference.
fn chan_of(chan: Value) -> ManuallyDrop<Arc<Chan>> {
    // SAFETY: `chan` is a live `KIND_CHANNEL` cell whose slot holds the `Arc` pointer.
    let raw = unsafe { crate::read_i64(crate::as_obj(chan), crate::HANDLE_PTR_OFFSET) };
    ManuallyDrop::new(unsafe { Arc::from_raw(raw as usize as *const Chan) })
}

/// Opens a structured scope: builds a nursery, applies `body` to it, then joins
/// every task spawned into the nursery before returning `body`'s result. Consumes
/// `body`. Runs inside a task (the joins park it). The nursery value handed to
/// `body` is borrowed — it lives only for the scope.
#[unsafe(no_mangle)]
pub extern "C" fn fai_scope(body: Value) -> Value {
    scope(Box::new(move |nursery| {
        // Hand `body` ownership of one nursery reference (the uniform consume
        // convention: the body drops it at its last use). `scope` keeps its own
        // `Arc<Nursery>` for the join, independent of this Fai cell.
        let nursery_value = nursery_handle_value(nursery);
        let args = [nursery_value];
        // SAFETY: `body` is an arity-1 closure taking the nursery; it consumes it.
        unsafe { crate::fai_apply_n(body, 1, args.as_ptr()) }
    }))
}

struct CleanupGuard(Option<Arc<Task>>);

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        if let Some(task) = &self.0
            && task.cleanup_depth.fetch_sub(1, Ordering::AcqRel) == 1
            && task.cancelled.load(Ordering::Acquire)
        {
            cancel_children(task);
        }
    }
}

pub(crate) fn cleanup<T>(body: impl FnOnce() -> T) -> T {
    let task = current_task_opt();
    if let Some(task) = &task {
        task.cleanup_depth.fetch_add(1, Ordering::AcqRel);
    }
    let _guard = CleanupGuard(task);
    body()
}

/// Run bounded resource cleanup with cancellation temporarily masked. The sticky
/// flag is retained, and new cleanup children are cancelled when the mask ends.
#[unsafe(no_mangle)]
pub extern "C" fn fai_cleanup(body: Value) -> Value {
    cleanup(|| {
        // SAFETY: the standard wrapper supplies an owned Unit -> value closure.
        unsafe { crate::fai_apply_n(body, 1, [crate::FAI_UNIT].as_ptr()) }
    })
}

/// Spawns `thunk` (a `Unit -> 'a` closure) into `nursery`, returning its `Task`
/// handle. The thunk's captured graph is marked shared (it runs on another worker)
/// and so is the result (it returns to the awaiter's worker). Consumes `nursery`
/// (a borrowed reference passed per call) and `thunk`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_spawn(nursery: Value, thunk: Value) -> Value {
    crate::fai_mark_shared(thunk);
    let handle = {
        let n = nursery_of(nursery);
        spawn_in(
            &n,
            Box::new(move || {
                let args = [crate::FAI_UNIT];
                // SAFETY: `thunk` is an arity-1 closure; one owned `Unit` argument.
                let result = unsafe { crate::fai_apply_n(thunk, 1, args.as_ptr()) };
                crate::fai_mark_shared(result)
            }),
        )
    };
    crate::fai_drop(nursery);
    task_handle_value(handle)
}

/// Awaits a task's result, parking the caller until it completes. The result is
/// duplicated out (so another reference may await it again). Consumes the handle.
#[unsafe(no_mangle)]
pub extern "C" fn fai_await(task: Value) -> Value {
    let result = await_handle(&handle_of(task));
    crate::fai_drop(task);
    result
}

/// Cancels a spawned task and its descendant subtree (a no-op if it already
/// finished): the tasks observe the sticky cancellation flag at their next park
/// point and unwind, freeing resources by reference counting. Consumes the handle;
/// returns `Unit`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_cancel(task: Value) -> Value {
    cancel_handle(&handle_of(task));
    crate::fai_drop(task);
    crate::FAI_UNIT
}

/// Creates a bounded channel of the given capacity (a Fai `Int`); returns a
/// `Channel` handle. Nonpositive capacities become one. Positive capacities
/// clamp to the platform's `usize` range and reserve no storage up front.
#[unsafe(no_mangle)]
pub extern "C" fn fai_channel(capacity: Value) -> Value {
    let requested = crate::unbox_int(capacity);
    crate::fai_drop(capacity);
    let capacity = usize::try_from(requested.max(1)).unwrap_or(usize::MAX);
    channel_handle_value(channel(capacity))
}

/// Sends a value on a channel, parking while full. Publication transfers the
/// message to one receiver or to the channel's discard path. Consumes both
/// operands; returns `Unit`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_send(chan: Value, v: Value) -> Value {
    crate::publish_message(v);
    chan_send(&chan_of(chan), v);
    crate::fai_drop(chan);
    crate::FAI_UNIT
}

/// Receives a value, parking while empty. Returns a standard `Option`: `Some v`
/// (tag 1) or `None` (tag 0, an immediate) once the channel is closed and drained.
/// Consumes the `Channel` handle.
#[unsafe(no_mangle)]
pub extern "C" fn fai_recv(chan: Value) -> Value {
    let received = chan_recv(&chan_of(chan));
    crate::fai_drop(chan);
    match received {
        Some(v) => crate::some_value(v),
        None => 1,
    }
}

/// Closes a channel (receivers drain, then get `None`; senders discard their
/// payloads and return). Consumes the handle.
#[unsafe(no_mangle)]
pub extern "C" fn fai_close(chan: Value) -> Value {
    chan_close(&chan_of(chan));
    crate::fai_drop(chan);
    crate::FAI_UNIT
}

/// Runs `main_thunk` (`Unit -> a`) as the program's root task on the scheduler,
/// blocking until it finishes. The entry trampoline uses this for a program that
/// uses concurrency.
#[unsafe(no_mangle)]
pub extern "C" fn fai_block_on(main_thunk: Value) -> Value {
    block_on(Box::new(move || {
        let args = [crate::FAI_UNIT];
        // SAFETY: arity-1 root closure; one owned `Unit` argument.
        unsafe { crate::fai_apply_n(main_thunk, 1, args.as_ptr()) }
    }))
}

/// An inert waiter for testing queue operations without starting workers.
#[cfg(test)]
pub(crate) fn idle_waiter() -> Parked {
    Parked(Arc::new(Task {
        coro: Mutex::new(Execution::Finished),
        yielder: AtomicPtr::new(std::ptr::null_mut()),
        cancelled: AtomicBool::new(false),
        cleanup_depth: AtomicUsize::new(0),
        channel_waiting: AtomicBool::new(false),
        timer_waiting: AtomicBool::new(false),
        #[cfg(target_os = "linux")]
        send_result: std::sync::atomic::AtomicI32::new(i32::MIN),
        children: Mutex::new(Children::default()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle_child() -> Arc<Task> {
        idle_waiter().0
    }

    #[test]
    fn registering_a_large_live_group_visits_linearly_many_siblings() {
        let mut children = Children::default();
        let live: Vec<_> = (0..4097).map(|_| idle_child()).collect();
        for task in &live {
            children.register(task);
        }
        assert!(children.examined <= 2 * live.len(), "{} entries visited", children.examined);
        let snapshot = children.snapshot();
        assert_eq!(snapshot.len(), live.len());
        assert!(snapshot.iter().zip(&live).all(|(a, b)| Arc::ptr_eq(a, b)));
    }

    #[test]
    fn short_lived_siblings_leave_bounded_weak_storage() {
        let mut children = Children::default();
        let retained = idle_child();
        children.register(&retained);
        for _ in 0..10_000 {
            children.register(&idle_child());
            assert!(children.tasks.len() <= 8);
        }
        let live = children.snapshot();
        assert_eq!(children.tasks.len(), 1);
        assert_eq!(live.len(), 1);
        assert!(Arc::ptr_eq(&live[0], &retained));
    }

    #[test]
    fn a_cancellation_snapshot_prunes_between_registration_batches() {
        let mut children = Children::default();
        let first = idle_child();
        let last = idle_child();
        children.register(&first);
        children.register(&idle_child());
        children.register(&last);
        let snapshot = children.snapshot();
        assert_eq!(snapshot.len(), 2);
        assert!(Arc::ptr_eq(&snapshot[0], &first));
        assert!(Arc::ptr_eq(&snapshot[1], &last));
        drop(snapshot);
        drop(first);
        drop(last);
        assert!(children.snapshot().is_empty());
        assert!(children.tasks.is_empty());
    }

    #[test]
    fn cancellation_reaches_every_child_across_pruning_boundaries() {
        let result = block_on(Box::new(|| {
            let ch = channel(1);
            let mut children = Vec::new();
            for _ in 0..33 {
                let gate = Arc::clone(&ch);
                children.push(spawn(Box::new(move || {
                    let _ = chan_recv(&gate);
                    imm(i64::from(is_cancelled()))
                })));
            }
            cancel_task(&current_task());
            // A missed child must finish too, reporting it was not cancelled.
            chan_close(&ch);
            imm(children.iter().map(|c| of_imm(await_handle(c))).sum())
        }));
        assert_eq!(of_imm(result), 33);
    }

    #[test]
    fn cleanup_masks_and_restores_sticky_cancellation() {
        let _guard = crate::tests::lock();
        block_on(Box::new(|| {
            cancel_task(&current_task());
            assert!(is_cancelled());
            cleanup(|| {
                assert!(!is_cancelled());
                assert!(!cancellation_probe().is_cancelled());
                let child = spawn(Box::new(|| {
                    assert!(!is_cancelled());
                    crate::FAI_UNIT
                }));
                assert_eq!(await_handle(&child), crate::FAI_UNIT);
            });
            assert!(is_cancelled());
            crate::FAI_UNIT
        }));
    }

    #[test]
    fn cleanup_channel_waiters_receive_notifications_after_cancellation() {
        let _guard = crate::tests::lock();
        block_on(Box::new(|| {
            cancel_task(&current_task());
            cleanup(|| {
                let values = channel(1);
                let sender = Arc::clone(&values);
                let child = spawn(Box::new(move || {
                    let observed = Arc::clone(&sender);
                    run_blocking(Box::new(move || {
                        while observed.state.lock().unwrap().recv_waiters.is_empty() {
                            std::thread::yield_now();
                        }
                    }));
                    chan_send(&sender, crate::FAI_UNIT);
                    crate::FAI_UNIT
                }));
                assert_eq!(chan_recv(&values), Some(crate::FAI_UNIT));
                await_handle(&child);
            });
            assert!(is_cancelled());
            crate::FAI_UNIT
        }));
    }

    #[test]
    fn a_channel_in_a_compact_chain_finalizes_only_after_its_last_owner() {
        let _guard = crate::tests::lock();
        let base = crate::live_count();
        let channel = channel(1);
        let weak = Arc::downgrade(&channel);
        let handle = channel_handle_value(channel);
        let retained = crate::fai_dup(handle);
        // SAFETY: the wrapper owns one transferred reference to the channel.
        let wrapper = unsafe { crate::fai_make_data(0, 1, [handle].as_ptr()) };
        crate::fai_drop(wrapper);
        assert!(weak.upgrade().is_some());
        crate::fai_drop(retained);
        assert!(weak.upgrade().is_none());
        assert_eq!(crate::live_count(), base);
    }

    #[test]
    fn resource_wrappers_share_equality_ordering_and_hash_identity() {
        let _guard = crate::tests::lock();
        let base = crate::live_count();
        let channel = channel(1);
        let a = channel_handle_value(channel.clone());
        let b = channel_handle_value(channel);
        let other = channel_handle_value(super::channel(1));
        assert_ne!(a, b, "separate wrappers around one resource");
        assert_eq!(crate::fai_equal_borrowed(a, b), 3);
        assert_eq!(crate::fai_compare_borrowed(a, b), 1);
        assert_eq!(crate::fai_hash_borrowed(a), crate::fai_hash_borrowed(b));
        assert_eq!(crate::fai_equal_borrowed(a, other), 1);
        assert_ne!(crate::fai_compare_borrowed(a, other), 1);
        crate::fai_drop(a);
        crate::fai_drop(b);
        crate::fai_drop(other);
        assert_eq!(crate::live_count(), base);
    }

    // The scheduler is process-global and starts on first use; these tests share
    // one pool. Bodies return plain immediate `Value`s (`n << 1 | 1`).
    fn imm(n: i64) -> Value {
        (n << 1) | 1
    }
    fn of_imm(v: Value) -> i64 {
        v >> 1
    }

    #[test]
    fn a_blocked_io_poller_counts_as_the_last_idle_worker() {
        let mut idle = Idle { sleeping: 15, polling: 1, ..Idle::default() };
        assert!(idle.fully_parked(16));
        assert_eq!(idle.leave_poll(true), (true, false));
        assert!(!idle.fully_parked(16));
    }

    #[test]
    fn a_busy_peer_still_requires_a_steal_recheck() {
        assert!(!Idle { sleeping: 2, polling: 1, ..Idle::default() }.fully_parked(4));
    }

    #[test]
    fn a_pool_without_a_poller_can_sleep_until_notified() {
        assert!(Idle { sleeping: 4, ..Idle::default() }.fully_parked(4));
    }

    #[test]
    fn a_condition_wake_covers_submissions_until_the_waiter_returns() {
        let mut idle = Idle { sleeping: 1, polling: 2, ..Idle::default() };
        assert_eq!(idle.request_worker(), Wake::Condition);
        assert_eq!(idle.request_worker(), Wake::None);
        assert_eq!(idle.requested, 0);
        idle.leave_condition();
        assert_eq!(idle.request_worker(), Wake::Poll);
        assert_eq!(idle.request_worker(), Wake::None);
        assert_eq!(idle.leave_poll(true), (false, false));
        assert_eq!(idle.request_worker(), Wake::Poll);
    }

    #[test]
    fn losing_the_last_poller_requests_a_replacement_even_without_a_submission() {
        let mut idle = Idle { sleeping: 2, polling: 2, ..Idle::default() };
        let signal = Condvar::new();
        assert_eq!(idle.leave_poll(true), (true, false));
        idle.replace_poller(&signal);
        assert!(!idle.notified);
        assert_eq!(idle.leave_poll(true), (true, false));
        idle.replace_poller(&signal);
        assert!(idle.notified);
        // The first worker to leave can find work instead of polling.
        idle.leave_condition();
        idle.replace_poller(&signal);
        assert!(idle.notified);
        idle.leave_condition();
        idle.replace_poller(&signal);
        assert!(!idle.notified);
    }

    #[test]
    fn a_busy_poll_does_not_consume_a_condition_notification() {
        let mut idle = Idle { sleeping: 1, polling: 2, ..Idle::default() };
        assert_eq!(idle.request_worker(), Wake::Condition);
        assert_eq!(idle.leave_poll(false), (false, false));
        assert_eq!(idle.request_worker(), Wake::None);
        assert!(idle.notified);
        assert!(idle.fully_parked(3));
    }

    #[test]
    fn an_available_poller_takes_the_first_ready_task_and_shares_the_rest() {
        let shared = Injector::new();
        assert_eq!(post_ready(&shared, 1, 2..4, true), (Some(1), 2));
        assert_eq!(shared.steal().success(), Some(2));
        assert_eq!(shared.steal().success(), Some(3));
        assert!(shared.is_empty());
    }

    #[test]
    fn a_poller_reserved_for_older_work_shares_even_a_single_new_task() {
        let shared = Injector::new();
        assert_eq!(post_ready(&shared, 1, std::iter::empty(), false), (None, 1));
        assert_eq!(shared.steal().success(), Some(1));
        assert!(shared.is_empty());
    }

    #[test]
    fn direct_pickup_respects_an_earlier_shared_submission() {
        let shared = Injector::new();
        shared.push(1);
        assert_eq!(post_ready(&shared, 2, std::iter::empty(), true), (None, 0));
        assert_eq!(shared.steal().success(), Some(1));
        assert_eq!(shared.steal().success(), Some(2));
    }

    mod proptests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn a_shared_wait_keeps_at_most_one_wake_in_flight(
                actions in proptest::collection::vec(0u8..6, 1..256)
            ) {
                let signal = Condvar::new();
                let mut idle = Idle::default();
                for action in actions {
                    match action {
                        0 if idle.polling < MAX_POLLERS => idle.polling += 1,
                        0 => idle.sleeping += 1,
                        1 if idle.sleeping > 0 => {
                            idle.leave_condition();
                            idle.replace_poller(&signal);
                        }
                        2 if idle.polling > 0 => {
                            idle.leave_poll(true);
                            idle.replace_poller(&signal);
                        }
                        3 => { idle.leave_poll(false); }
                        _ => {
                            let assigned = idle.notified || idle.requested != 0;
                            let waiting = idle.polling + idle.sleeping > 0;
                            prop_assert_eq!(idle.request_worker() != Wake::None, waiting && !assigned);
                        }
                    }
                    prop_assert!(idle.requested <= idle.polling);
                    prop_assert!(!idle.notified || idle.sleeping > 0);
                    prop_assert!(idle.requested + usize::from(idle.notified) <= 1);
                }
            }
        }
    }

    #[test]
    fn a_coalesced_batch_can_release_every_idle_poller() {
        let mut idle = Idle { polling: 3, ..Idle::default() };
        assert!(idle.reserve(2));
        assert!(!idle.reserve(usize::MAX));
        assert_eq!(idle.requested, 3);
        assert_eq!(idle.leave_poll(true), (false, true));
        assert_eq!(idle.leave_poll(true), (false, true));
        assert_eq!(idle.leave_poll(true), (false, false));
        assert!(!idle.reserve(1));
    }

    #[test]
    fn a_busy_readiness_check_forwards_an_idle_wake() {
        let mut idle = Idle { polling: 2, ..Idle::default() };
        assert!(idle.reserve(1));
        assert_eq!(idle.leave_poll(false), (false, true));
        assert_eq!(idle.polling, 2);
        assert_eq!(idle.leave_poll(true), (false, false));
        assert_eq!(idle.leave_poll(true), (true, false));
    }

    #[test]
    fn a_later_submission_can_claim_a_different_waiter() {
        let mut idle = Idle { polling: 2, ..Idle::default() };
        assert!(idle.reserve(1));
        assert_eq!(idle.leave_poll(true), (false, false));
        assert!(idle.reserve(1));
        assert_eq!(idle.leave_poll(true), (false, false));
        assert_eq!(idle.requested, 0);
    }

    #[test]
    fn repeated_runnable_handoffs_bound_the_next_readiness_check() {
        assert!(!poll_due(15, true));
        assert!(poll_due(16, true));
        assert!(poll_due(17, true));
    }

    #[test]
    fn other_wakeups_keep_the_existing_poll_budget() {
        assert!(!poll_due(63, false));
        assert!(poll_due(64, false));
    }

    #[cfg(not(windows))]
    mod stacks {
        use super::*;
        use corosensei::stack::Stack;

        fn returned(stack: TaskStack) -> SendCoro {
            let mut coro = Coroutine::with_stack(stack, |_, ()| None);
            assert!(matches!(coro.resume(()), CoroutineResult::Return(None)));
            SendCoro(coro)
        }

        #[test]
        fn a_completed_stack_can_run_a_new_suspending_body_on_another_thread() {
            let mut activity = Activity { live: 2, ..Activity::default() };
            let first = TaskStack::new(1024 * 1024).unwrap();
            let base = first.base();
            let completed = std::thread::spawn(move || returned(first)).join().unwrap();
            activity.finish(completed);
            let stack = activity.spares.pop().unwrap();
            assert_eq!(stack.base(), base);
            let mut second = Coroutine::with_stack(stack, |y, ()| {
                y.suspend(21);
                42
            });
            assert!(matches!(second.resume(()), CoroutineResult::Yield(21)));
            assert!(matches!(second.resume(()), CoroutineResult::Return(42)));
        }

        #[test]
        fn spare_capacity_is_bounded_across_a_burst() {
            let mut activity = Activity { live: SPARE_STACKS + 3, ..Activity::default() };
            while activity.live > 1 {
                activity.finish(returned(TaskStack::new(1024 * 1024).unwrap()));
            }
            assert_eq!(activity.spares.len(), SPARE_STACKS);
        }

        #[test]
        fn quiescence_releases_all_spares() {
            let mut activity = Activity { live: 2, ..Activity::default() };
            activity.finish(returned(TaskStack::new(1024 * 1024).unwrap()));
            assert_eq!(activity.spares.len(), 1);
            activity.finish(returned(TaskStack::new(1024 * 1024).unwrap()));
            assert!(activity.spares.is_empty());
            assert_eq!(activity.live, 0);
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn a_worker_transfers_a_returned_driver_stack_only_once() {
            let slot = WorkerSlot::default();
            let first = TaskStack::new(1024 * 1024).unwrap();
            let base = first.base();
            assert!(slot.put(returned(first)).is_none());
            let reused = slot.take().unwrap();
            assert!(slot.take().is_none());
            assert_eq!(reused.base(), base);
            let mut next = Coroutine::with_stack(reused, |y, ()| {
                y.suspend(12);
                25
            });
            assert!(matches!(next.resume(()), CoroutineResult::Yield(12)));
            assert!(matches!(next.resume(()), CoroutineResult::Return(25)));
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn an_occupied_driver_slot_returns_the_overflow_to_the_pool() {
            let slot = WorkerSlot::default();
            let first = TaskStack::new(1024 * 1024).unwrap();
            let second = TaskStack::new(1024 * 1024).unwrap();
            let (saved, extra) = (first.base(), second.base());
            assert!(slot.put(returned(first)).is_none());
            let mut pool = Activity { live: 2, ..Activity::default() };
            pool.recycle(slot.put(returned(second)).unwrap());
            assert_eq!(pool.spares.pop().unwrap().base(), extra);
            assert_eq!(slot.take().unwrap().base(), saved);
        }
    }

    #[test]
    fn migrated_task_reads_the_resuming_threads_context() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicI64;

        // In an optimized build, an inlined TLS access can retain the first
        // thread's Cell address across suspend, even though its value changes.
        fn body() -> Value {
            let before = is_cancelled();
            suspend_current(Suspend::Park);
            let after = is_cancelled();
            imm(i64::from(!before && after))
        }

        let result = Arc::new(AtomicI64::new(0));
        let done = Arc::clone(&result);
        let task = make_task(
            Box::new(body),
            Box::new(move |value| {
                done.store(value, Ordering::Release);
            }),
        );
        let first_task = Arc::clone(&task);
        let (ready, parked) = std::sync::mpsc::channel();
        let finish = Arc::new(Barrier::new(2));
        let first_finish = Arc::clone(&finish);
        let first = std::thread::spawn(move || {
            run_task(&first_task);
            ready.send(()).unwrap();
            // Keep this thread and its now-empty TLS cells alive while the task
            // resumes elsewhere. No scheduling timing determines the migration.
            first_finish.wait();
        });
        parked.recv().unwrap();
        task.cancelled.store(true, Ordering::Release);
        run_task(&task);
        finish.wait();
        first.join().unwrap();
        assert_eq!(result.load(Ordering::Acquire), imm(1));
    }

    #[test]
    fn a_task_acquires_its_stack_at_first_resume_and_keeps_it_while_parked() {
        let task = make_task(
            Box::new(|| {
                let before = current_yielder_ptr();
                park();
                assert_eq!(before, current_yielder_ptr());
                imm(7)
            }),
            Box::new(|value| assert_eq!(value, imm(7))),
        );
        assert!(matches!(*task.coro.lock().unwrap(), Execution::Pending(_)));
        assert!(task.yielder.load(Ordering::Relaxed).is_null());
        assert!(!run_task(&task));
        assert!(matches!(*task.coro.lock().unwrap(), Execution::Started(_)));
        assert!(!run_task(&task));
        assert!(matches!(*task.coro.lock().unwrap(), Execution::Finished));
    }

    fn driver_task(step: impl FnMut() -> Poll<()> + Send + 'static) -> (Arc<Task>, Arc<Nursery>) {
        let owner = Arc::new(Nursery { state: Mutex::new(NurseryState { live: 1, joiner: None }) });
        let job = Driver { step: Box::new(step), nursery: owner.clone() };
        (pending_task(Start::Driver(job)), owner)
    }

    #[test]
    fn a_driver_retains_its_stack_inside_a_callback_and_releases_it_between_inputs() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut first = true;
        let (task, owner) = driver_task(move || {
            tx.send(current_parked()).unwrap();
            if std::mem::take(&mut first) {
                let before = current_yielder_ptr();
                park();
                assert_eq!(before, current_yielder_ptr());
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        });
        assert!(!run_task(&task));
        let saved = rx.recv().unwrap();
        assert!(matches!(*task.coro.lock().unwrap(), Execution::Started(_)));
        assert!(!task.yielder.load(Ordering::Relaxed).is_null());
        assert!(!run_task(&task));
        assert!(matches!(*task.coro.lock().unwrap(), Execution::Pending(Start::Driver(_))));
        assert!(task.yielder.load(Ordering::Relaxed).is_null());
        assert_eq!(owner.state.lock().unwrap().live, 1);
        let other = task.clone();
        assert!(!std::thread::spawn(move || run_task(&other)).join().unwrap());
        assert!(rx.recv().unwrap().same_task(&saved));
        assert!(matches!(*task.coro.lock().unwrap(), Execution::Finished));
        assert!(!run_task(&task));
        assert_eq!(owner.state.lock().unwrap().live, 0);
    }

    #[test]
    fn a_voluntary_handoff_preserves_the_current_driver_frame() {
        let (task, owner) = driver_task(move || {
            let frame = current_yielder_ptr();
            suspend_current(Suspend::Runnable);
            assert_eq!(current_yielder_ptr(), frame);
            Poll::Ready(())
        });
        assert!(run_task(&task));
        assert!(matches!(*task.coro.lock().unwrap(), Execution::Started(_)));
        assert!(!task.yielder.load(Ordering::Relaxed).is_null());
        assert_eq!(owner.state.lock().unwrap().live, 1);
        assert!(!run_task(&task));
        assert_eq!(owner.state.lock().unwrap().live, 0);
    }

    #[test]
    fn a_cancelled_driver_reenters_its_step_for_cleanup() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (task, owner) = driver_task(move || {
            let cancelled = is_cancelled();
            tx.send(cancelled).unwrap();
            if cancelled { Poll::Ready(()) } else { Poll::Pending }
        });
        assert!(!run_task(&task));
        assert!(!rx.recv().unwrap());
        cancel_task(&task);
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap());
        assert!(!run_task(&task));
        assert_eq!(owner.state.lock().unwrap().live, 0);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn an_early_wake_cannot_overlap_two_steps() {
        let (tx, rx) = std::sync::mpsc::channel();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let stop = barrier.clone();
        let (started, ready) = std::sync::mpsc::channel();
        let mut first = true;
        let (task, owner) = driver_task(move || {
            if std::mem::take(&mut first) {
                started.send(()).unwrap();
                stop.wait();
                tx.send(1).unwrap();
                Poll::Pending
            } else {
                tx.send(2).unwrap();
                Poll::Ready(())
            }
        });
        std::thread::scope(|scope| {
            scope.spawn(|| assert!(!run_task(&task)));
            ready.recv_timeout(Duration::from_secs(5)).unwrap();
            scope.spawn(|| assert!(!run_task(&task)));
            barrier.wait();
        });
        assert_eq!(rx.into_iter().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(owner.state.lock().unwrap().live, 0);
    }

    #[test]
    fn competing_first_wakes_complete_a_task_exactly_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let entered = Arc::clone(&calls);
        let finished = Arc::clone(&calls);
        let task = make_task(
            Box::new(move || {
                assert_eq!(entered.fetch_add(1, Ordering::Relaxed), 0);
                imm(9)
            }),
            Box::new(move |value| {
                assert_eq!(value, imm(9));
                assert_eq!(finished.fetch_add(1, Ordering::Relaxed), 1);
            }),
        );
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let run = || {
                start.wait();
                assert!(!run_task(&task));
            };
            scope.spawn(run);
            run();
        });
        assert!(!run_task(&task));
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn cancellation_before_first_resume_reaches_the_body_and_completion() {
        let (send, receive) = std::sync::mpsc::channel();
        let task = make_task(
            Box::new(|| imm(i64::from(is_cancelled()))),
            Box::new(move |value| send.send(value).unwrap()),
        );
        cancel_task(&task);
        assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap(), imm(1));
        assert!(!run_task(&task));
        assert!(matches!(*task.coro.lock().unwrap(), Execution::Finished));
    }

    #[test]
    fn block_on_returns_a_simple_result() {
        let r = block_on(Box::new(|| imm(42)));
        assert_eq!(of_imm(r), 42);
    }

    #[test]
    fn spawn_and_await_one_child() {
        let r = block_on(Box::new(|| {
            let h = spawn(Box::new(|| imm(7)));
            let v = await_handle(&h);
            imm(of_imm(v) + 1)
        }));
        assert_eq!(of_imm(r), 8);
    }

    #[test]
    fn fan_out_fan_in_sum() {
        let r = block_on(Box::new(|| {
            let handles: Vec<_> = (0..64).map(|i| spawn(Box::new(move || imm(i)))).collect();
            let mut sum = 0;
            for h in &handles {
                sum += of_imm(await_handle(h));
            }
            imm(sum)
        }));
        assert_eq!(of_imm(r), (0..64).sum::<i64>());
    }

    #[test]
    fn nested_spawns() {
        let r = block_on(Box::new(|| {
            let outer = spawn(Box::new(|| {
                let inner = spawn(Box::new(|| imm(10)));
                imm(of_imm(await_handle(&inner)) * 2)
            }));
            await_handle(&outer)
        }));
        assert_eq!(of_imm(r), 20);
    }

    #[test]
    fn channel_producer_consumer() {
        let r = block_on(Box::new(|| {
            let ch = channel(4);
            let producer = {
                let ch = Arc::clone(&ch);
                spawn(Box::new(move || {
                    for i in 0..100 {
                        chan_send(&ch, imm(i));
                    }
                    chan_close(&ch);
                    imm(0)
                }))
            };
            let mut total = 0;
            while let Some(v) = chan_recv(&ch) {
                total += of_imm(v);
            }
            await_handle(&producer);
            imm(total)
        }));
        assert_eq!(of_imm(r), (0..100).sum::<i64>());
    }

    #[test]
    fn scope_joins_unawaited_children() {
        use std::sync::atomic::{AtomicI64, Ordering};
        static RAN: AtomicI64 = AtomicI64::new(0);
        RAN.store(0, Ordering::SeqCst);
        let r = block_on(Box::new(|| {
            scope(Box::new(|nursery| {
                for _ in 0..32 {
                    // Spawned but never explicitly awaited: the scope must join them.
                    let _ = spawn_in(
                        &nursery,
                        Box::new(|| {
                            RAN.fetch_add(1, Ordering::SeqCst);
                            imm(0)
                        }),
                    );
                }
                imm(7)
            }))
        }));
        assert_eq!(of_imm(r), 7, "the scope returns its body's result");
        assert_eq!(RAN.load(Ordering::SeqCst), 32, "every spawned child ran before scope returned");
    }

    #[track_caller]
    fn assert_completed_results_released(make_result: fn() -> Value) {
        let _guard = crate::tests::lock();
        let baseline = crate::live_count();
        let gate = channel(1);
        let (batches, completed) = std::sync::mpsc::channel();
        let root = {
            let gate = Arc::clone(&gate);
            spawn(Box::new(move || {
                scope(Box::new(move |nursery| {
                    for _ in 0..4 {
                        let mut observations = Vec::new();
                        for _ in 0..16 {
                            let child = spawn_in(
                                &nursery,
                                Box::new(move || crate::fai_mark_shared(make_result())),
                            );
                            let handle = Arc::downgrade(&child);
                            let task = child.task.lock().unwrap().clone();
                            crate::fai_drop(await_handle(&child));
                            drop(child);
                            observations.push((handle, task));
                        }
                        batches.send(observations).unwrap();
                        chan_recv(&gate);
                    }
                    imm(0)
                }))
            }))
        };
        let mut retained = 0;
        for _ in 0..4 {
            let batch = completed.recv().unwrap();
            while batch.iter().any(|(_, task)| task.strong_count() != 0) {
                std::thread::yield_now();
            }
            retained += batch.iter().filter(|(handle, _)| handle.strong_count() != 0).count();
            // Let the still-open scope continue even when an assertion will fail,
            // so the test never strands a task on the process-global scheduler.
            chan_send(&gate, imm(0));
        }
        block_on(Box::new(move || await_handle(&root)));
        assert_eq!(crate::live_count(), baseline);
        assert_eq!(retained, 0, "completed results were retained before scope exit");
    }

    #[test]
    fn nursery_releases_completed_string_results_while_open() {
        assert_completed_results_released(|| crate::make_string(&vec![b'x'; 16 * 1024]));
    }

    #[test]
    fn nursery_releases_completed_array_results_while_open() {
        assert_completed_results_released(|| {
            let mut array = crate::fai_array_with_capacity(imm(1024));
            for _ in 0..1024 {
                array = crate::fai_array_push(array, imm(7));
            }
            array
        });
    }

    #[test]
    fn nursery_exit_keeps_results_owned_by_public_handles() {
        let _guard = crate::tests::lock();
        let baseline = crate::live_count();
        let (send, receive) = std::sync::mpsc::channel();
        block_on(Box::new(move || {
            scope(Box::new(move |nursery| {
                let handle = spawn_in(
                    &nursery,
                    Box::new(|| crate::fai_mark_shared(crate::make_string(b"kept"))),
                );
                send.send(handle).unwrap();
                imm(0)
            }))
        }));
        let handle = receive.recv().unwrap();
        let result = block_on(Box::new(move || {
            let first = await_handle(&handle);
            let second = await_handle(&handle);
            let equal =
                crate::read_string(first) == b"kept" && crate::read_string(second) == b"kept";
            crate::fai_drop(first);
            crate::fai_drop(second);
            imm(i64::from(equal))
        }));
        assert_eq!(result, imm(1));
        assert_eq!(crate::live_count(), baseline);
    }

    #[test]
    fn nursery_joins_descendants_spawned_while_it_is_joining() {
        let child_gate = channel(1);
        let grandchild_gate = channel(1);
        let (events, received) = std::sync::mpsc::channel();
        let (send_owner, receive_owner) = std::sync::mpsc::channel();
        let root = {
            let child_gate = Arc::clone(&child_gate);
            let grandchild_gate = Arc::clone(&grandchild_gate);
            spawn(Box::new(move || {
                scope(Box::new(move |nursery| {
                    let owner = Arc::clone(&nursery);
                    let child_events = events.clone();
                    let child = spawn_in(
                        &nursery,
                        Box::new(move || {
                            chan_recv(&child_gate);
                            spawn_in(
                                &owner,
                                Box::new(move || {
                                    child_events.send("grandchild").unwrap();
                                    chan_recv(&grandchild_gate);
                                    imm(0)
                                }),
                            );
                            imm(0)
                        }),
                    );
                    send_owner
                        .send((Arc::clone(&nursery), child.task.lock().unwrap().clone()))
                        .unwrap();
                    events.send("joining").unwrap();
                    imm(42)
                }))
            }))
        };
        assert_eq!(received.recv().unwrap(), "joining");
        let (nursery, parent_task) = receive_owner.recv().unwrap();
        chan_send(&child_gate, imm(0));
        assert_eq!(received.recv().unwrap(), "grandchild");
        while parent_task.strong_count() != 0 {
            std::thread::yield_now();
        }
        let waiting = loop {
            if nursery.state.lock().unwrap().joiner.is_some() {
                break true;
            }
            if root.state.lock().unwrap().done {
                break false;
            }
            std::thread::yield_now();
        };
        let live = nursery.state.lock().unwrap().live;
        chan_send(&grandchild_gate, imm(0));
        assert_eq!(block_on(Box::new(move || await_handle(&root))), imm(42));
        assert!(waiting, "the scope returned before its grandchild completed");
        assert_eq!(live, 1, "only the blocked grandchild remains registered");
    }

    #[test]
    fn many_tasks_fan_out() {
        // Far more tasks than workers: they multiplex onto the pool (the M:N point).
        const N: i64 = 1000;
        let r = block_on(Box::new(|| {
            scope(Box::new(|nursery| {
                let handles: Vec<_> =
                    (0..N).map(|i| spawn_in(&nursery, Box::new(move || imm(i)))).collect();
                let mut sum = 0;
                for h in &handles {
                    sum += of_imm(await_handle(h));
                }
                imm(sum)
            }))
        }));
        assert_eq!(of_imm(r), (0..N).sum::<i64>());
    }

    #[test]
    fn await_the_same_handle_twice_is_memoized() {
        let r = block_on(Box::new(|| {
            scope(Box::new(|nursery| {
                let h = spawn_in(&nursery, Box::new(|| imm(21)));
                let a = of_imm(await_handle(&h));
                let b = of_imm(await_handle(&h));
                imm(a + b)
            }))
        }));
        assert_eq!(of_imm(r), 42, "a second await returns the same (memoized) result");
    }

    #[test]
    fn empty_scope_returns_its_body() {
        // A scope that spawns nothing is just its body's value.
        let r = block_on(Box::new(|| scope(Box::new(|_nursery| imm(5)))));
        assert_eq!(of_imm(r), 5);
    }

    #[test]
    fn deeply_nested_scopes() {
        // Each level opens a scope and spawns a task that recurses one level deeper,
        // so scopes nest across tasks.
        fn nest(depth: i64) -> Value {
            if depth == 0 {
                return imm(0);
            }
            scope(Box::new(move |nursery| {
                let h = spawn_in(&nursery, Box::new(move || imm(1 + of_imm(nest(depth - 1)))));
                await_handle(&h)
            }))
        }
        let r = block_on(Box::new(|| nest(24)));
        assert_eq!(of_imm(r), 24);
    }

    #[test]
    fn channel_capacity_one_serializes_with_backpressure() {
        // Capacity 1: the producer blocks after each send until the consumer drains
        // a slot, so the two interleave one item at a time.
        let r = block_on(Box::new(|| {
            scope(Box::new(|nursery| {
                let ch = channel(1);
                {
                    let ch = Arc::clone(&ch);
                    let _ = spawn_in(
                        &nursery,
                        Box::new(move || {
                            for i in 1..=50 {
                                chan_send(&ch, imm(i));
                            }
                            chan_close(&ch);
                            imm(0)
                        }),
                    );
                }
                let mut total = 0;
                while let Some(v) = chan_recv(&ch) {
                    total += of_imm(v);
                }
                imm(total)
            }))
        }));
        assert_eq!(of_imm(r), (1..=50).sum::<i64>());
    }

    #[track_caller]
    fn assert_fai_channel_capacity(requested: i64, expected: usize) {
        let _guard = crate::tests::lock();
        let baseline = crate::live_count();
        let value = fai_channel(crate::fai_box_int(requested));
        let (actual, reserved) = {
            let channel = chan_of(value);
            let reserved = channel.state.lock().unwrap().buf.capacity();
            (channel.capacity, reserved)
        };
        crate::fai_drop(value);
        assert_eq!(actual, expected);
        assert_eq!(reserved, 0, "capacity is a limit, not an eager reservation");
        assert_eq!(crate::live_count(), baseline, "boxed capacity must be consumed");
    }

    #[test]
    fn negative_channel_capacity_clamps_to_one() {
        assert_fai_channel_capacity(-1, 1);
    }

    #[test]
    fn minimum_channel_capacity_clamps_and_releases_the_box() {
        assert_fai_channel_capacity(i64::MIN, 1);
    }

    #[test]
    fn maximum_channel_capacity_is_decoded_without_reservation() {
        assert_fai_channel_capacity(i64::MAX, usize::try_from(i64::MAX).unwrap_or(usize::MAX));
    }

    #[test]
    fn zero_channel_capacity_clamps_to_one() {
        assert_fai_channel_capacity(0, 1);
    }

    #[test]
    fn maximum_immediate_channel_capacity_is_preserved() {
        let maximum = (1i64 << 62) - 1;
        assert_fai_channel_capacity(maximum, usize::try_from(maximum).unwrap_or(usize::MAX));
    }

    #[test]
    fn first_boxed_channel_capacity_is_preserved() {
        let capacity = 1i64 << 62;
        assert_fai_channel_capacity(capacity, usize::try_from(capacity).unwrap_or(usize::MAX));
    }

    #[test]
    fn minimum_immediate_channel_capacity_clamps_to_one() {
        assert_fai_channel_capacity(-(1i64 << 62), 1);
    }

    #[test]
    fn boxed_negative_channel_capacity_clamps_to_one() {
        assert_fai_channel_capacity(-(1i64 << 62) - 1, 1);
    }

    #[test]
    fn negative_capacity_enforces_backpressure_before_a_second_send() {
        let _guard = crate::tests::lock();
        let baseline = crate::live_count();
        let value = fai_channel(crate::make_int(-1));
        let channel = Arc::clone(&chan_of(value));
        chan_send(&channel, imm(1));
        let producer = {
            let channel = Arc::clone(&channel);
            spawn(Box::new(move || {
                chan_send(&channel, imm(2));
                imm(0)
            }))
        };
        let blocked = loop {
            if !channel.state.lock().unwrap().send_waiters.is_empty() {
                break true;
            }
            if producer.state.lock().unwrap().done {
                break false;
            }
            std::thread::yield_now();
        };
        let received = block_on(Box::new(move || {
            let first = chan_recv(&channel).unwrap();
            let second = chan_recv(&channel).unwrap();
            await_handle(&producer);
            chan_close(&channel);
            imm(of_imm(first) * 10 + of_imm(second))
        }));
        crate::fai_drop(value);
        assert!(blocked, "the second send must wait for the capacity-one slot");
        assert_eq!(received, imm(12));
        assert_eq!(crate::live_count(), baseline);
    }

    #[test]
    fn channel_recv_receives_a_value_sent_concurrently() {
        // The consumer may recv before the producer sends (parking on the empty
        // channel) or after; either way it receives the value.
        let r = block_on(Box::new(|| {
            scope(Box::new(|nursery| {
                let ch = channel(4);
                {
                    let ch = Arc::clone(&ch);
                    let _ = spawn_in(
                        &nursery,
                        Box::new(move || {
                            chan_send(&ch, imm(99));
                            chan_close(&ch);
                            imm(0)
                        }),
                    );
                }
                match chan_recv(&ch) {
                    Some(v) => imm(of_imm(v)),
                    None => imm(-1),
                }
            }))
        }));
        assert_eq!(of_imm(r), 99);
    }

    #[test]
    fn channel_close_rejects_later_sends_and_keeps_end_of_stream() {
        let _guard = crate::tests::lock();
        let base = crate::live_count();
        let ch = channel(2);
        chan_close(&ch);
        assert_eq!(chan_recv(&ch), None);
        chan_send(&ch, crate::fai_box_int(i64::MAX));
        assert_eq!(chan_recv(&ch), None);
        drop(ch);
        assert_eq!(crate::live_count(), base);
    }

    /// Waits for actual waiter registration, rather than guessing how long a
    /// scheduled producer takes to park. Called on the test's OS thread.
    fn wait_for_channel_senders(ch: &Arc<Chan>, count: usize) {
        while ch.state.lock().unwrap().send_waiters.len() < count {
            std::thread::yield_now();
        }
    }

    fn wait_for_channel_receivers(ch: &Arc<Chan>, count: usize) {
        while ch.state.lock().unwrap().recv_waiters.len() < count {
            std::thread::yield_now();
        }
    }

    fn wait_for_completion(handle: &Arc<Handle>) {
        while !handle.state.lock().unwrap().done {
            std::thread::yield_now();
        }
    }

    fn spawn_channel_receiver(ch: &Arc<Chan>) -> Arc<Handle> {
        let ch = Arc::clone(ch);
        spawn(Box::new(move || chan_recv(&ch).unwrap_or(imm(-1))))
    }

    #[test]
    fn channel_waiters_remove_cancelled_receivers_without_a_later_send() {
        let ch = channel(1);
        for _ in 0..4 {
            let receiver = spawn_channel_receiver(&ch);
            wait_for_channel_receivers(&ch, 1);
            cancel_handle(&receiver);
            wait_for_completion(&receiver);
            assert!(ch.state.lock().unwrap().recv_waiters.is_empty());
        }
    }

    #[test]
    fn channel_waiters_cancelled_receiver_does_not_steal_the_next_wake() {
        let ch = channel(1);
        let live = spawn_channel_receiver(&ch);
        wait_for_channel_receivers(&ch, 1);
        let cancelled = spawn_channel_receiver(&ch);
        wait_for_channel_receivers(&ch, 2);
        cancel_handle(&cancelled);
        wait_for_completion(&cancelled);
        chan_send(&ch, imm(42));
        assert_eq!(block_on(Box::new(move || await_handle(&live))), imm(42));
        assert!(ch.state.lock().unwrap().recv_waiters.is_empty());
    }

    #[test]
    fn channel_waiters_cancelled_sender_does_not_steal_the_next_wake() {
        let ch = channel(1);
        chan_send(&ch, imm(7));
        let live = {
            let ch = Arc::clone(&ch);
            spawn(Box::new(move || {
                chan_send(&ch, imm(42));
                imm(1)
            }))
        };
        wait_for_channel_senders(&ch, 1);
        let cancelled = {
            let ch = Arc::clone(&ch);
            spawn(Box::new(move || {
                chan_send(&ch, imm(99));
                imm(2)
            }))
        };
        wait_for_channel_senders(&ch, 2);
        cancel_handle(&cancelled);
        wait_for_completion(&cancelled);
        assert_eq!(chan_recv(&ch), Some(imm(7)));
        assert_eq!(block_on(Box::new(move || await_handle(&live))), imm(1));
        assert_eq!(chan_recv(&ch), Some(imm(42)));
        assert!(ch.state.lock().unwrap().send_waiters.is_empty());
    }

    #[test]
    fn channel_waiters_skip_cancelled_receiver_before_it_unregisters() {
        let ch = channel(1);
        let live = spawn_channel_receiver(&ch);
        wait_for_channel_receivers(&ch, 1);
        let cancelled = spawn_channel_receiver(&ch);
        wait_for_channel_receivers(&ch, 2);
        let task = cancelled.task.lock().unwrap().upgrade().unwrap();
        let parked = task.coro.lock().unwrap();
        cancel_handle(&cancelled);
        chan_send(&ch, imm(42));
        drop(parked);
        assert_eq!(block_on(Box::new(move || await_handle(&live))), imm(42));
    }

    #[test]
    fn channel_waiters_cancelled_selected_receiver_forwards_readiness() {
        let ch = channel(1);
        let live = spawn_channel_receiver(&ch);
        wait_for_channel_receivers(&ch, 1);
        let cancelled = spawn_channel_receiver(&ch);
        wait_for_channel_receivers(&ch, 2);
        let task = cancelled.task.lock().unwrap().upgrade().unwrap();
        let parked = task.coro.lock().unwrap();
        // Pause a send between committing the value/selecting its waiter and
        // scheduling it. Cancellation wins after selection but before resumption.
        let selected = {
            let mut state = ch.state.lock().unwrap();
            state.buf.push_back(imm(42));
            take_channel_waiter(&mut state.recv_waiters).unwrap()
        };
        assert!(Arc::ptr_eq(&selected, &task));
        cancel_handle(&cancelled);
        schedule(selected);
        drop(parked);
        assert_eq!(block_on(Box::new(move || await_handle(&live))), imm(42));
    }

    #[test]
    fn channel_waiters_cancelled_selected_sender_forwards_readiness() {
        let ch = channel(1);
        chan_send(&ch, imm(7));
        let live = {
            let ch = Arc::clone(&ch);
            spawn(Box::new(move || {
                chan_send(&ch, imm(42));
                imm(1)
            }))
        };
        wait_for_channel_senders(&ch, 1);
        let cancelled = {
            let ch = Arc::clone(&ch);
            spawn(Box::new(move || {
                chan_send(&ch, imm(99));
                imm(2)
            }))
        };
        wait_for_channel_senders(&ch, 2);
        let task = cancelled.task.lock().unwrap().upgrade().unwrap();
        let parked = task.coro.lock().unwrap();
        // Pause a receive after freeing a slot and selecting its sender.
        let selected = {
            let mut state = ch.state.lock().unwrap();
            assert_eq!(state.buf.pop_front(), Some(imm(7)));
            take_channel_waiter(&mut state.send_waiters).unwrap()
        };
        assert!(Arc::ptr_eq(&selected, &task));
        cancel_handle(&cancelled);
        schedule(selected);
        drop(parked);
        assert_eq!(block_on(Box::new(move || await_handle(&live))), imm(1));
        assert_eq!(chan_recv(&ch), Some(imm(42)));
    }

    #[test]
    fn channel_waiters_spurious_wakes_keep_one_live_registration() {
        let ch = channel(1);
        let receiver = spawn_channel_receiver(&ch);
        wait_for_channel_receivers(&ch, 1);
        let task = receiver.task.lock().unwrap().upgrade().unwrap();
        for _ in 0..4 {
            let previous = ch.state.lock().unwrap().registrations;
            schedule(Arc::clone(&task));
            wait_for_registration(&ch, previous + 1, &task);
        }
        cancel_handle(&receiver);
        wait_for_completion(&receiver);
        assert!(ch.state.lock().unwrap().recv_waiters.is_empty());
        assert!(!task.channel_waiting.load(Ordering::Acquire));
    }

    fn wait_for_registration(ch: &Chan, count: usize, task: &Arc<Task>) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let state = ch.state.lock().unwrap();
            if state.registrations >= count {
                assert_eq!(state.recv_waiters.len(), 1);
                assert!(Arc::ptr_eq(&state.recv_waiters[0], task));
                assert!(task.channel_waiting.load(Ordering::Acquire));
                break;
            }
            drop(state);
            assert!(std::time::Instant::now() < deadline, "receiver failed to re-register");
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_delayed_close_notification_cannot_disarm_a_later_channel_wait() {
        let first = channel(1);
        let second = channel(1);
        let receiver = {
            let first = Arc::clone(&first);
            let second = Arc::clone(&second);
            spawn(Box::new(move || {
                assert_eq!(chan_recv(&first), None);
                chan_recv(&second).unwrap()
            }))
        };
        wait_for_channel_receivers(&first, 1);
        let mut closing = {
            let mut state = first.state.lock().unwrap();
            state.closed = true;
            take_all_channel_waiters(&mut state.recv_waiters)
        };
        let task = closing.pop().unwrap();
        // A separate wake lets the task reach its next receive before the
        // closing thread gets around to scheduling the detached list.
        schedule(Arc::clone(&task));
        wait_for_registration(&second, 1, &task);
        schedule(Arc::clone(&task));
        wait_for_registration(&second, 2, &task);
        chan_send(&second, imm(42));
        assert_eq!(block_on(Box::new(move || await_handle(&receiver))), imm(42));
        assert!(!task.channel_waiting.load(Ordering::Acquire));
    }

    #[test]
    fn closing_skips_an_already_retracted_channel_wait() {
        let task = idle_child();
        let mut entries = vec![Arc::clone(&task)];
        assert!(take_all_channel_waiters(&mut entries).is_empty());
        assert!(entries.is_empty());
        assert_eq!(Arc::strong_count(&task), 1);
    }

    #[test]
    fn channel_waiters_remove_cancelled_senders_without_a_later_receive() {
        let _guard = crate::tests::lock();
        let base = crate::live_count();
        let ch = channel(1);
        chan_send(&ch, imm(7));
        for _ in 0..4 {
            let sender = {
                let ch = Arc::clone(&ch);
                spawn(Box::new(move || {
                    chan_send(&ch, crate::fai_box_int(i64::MAX));
                    imm(1)
                }))
            };
            wait_for_channel_senders(&ch, 1);
            cancel_handle(&sender);
            wait_for_completion(&sender);
            assert!(ch.state.lock().unwrap().send_waiters.is_empty());
        }
        block_on(Box::new(|| imm(0)));
        drop(ch);
        assert_eq!(crate::live_count(), base);
    }

    #[test]
    fn channel_close_wakes_all_senders_without_draining() {
        let _guard = crate::tests::lock();
        let base = crate::live_count();
        let ch = channel(1);
        chan_send(&ch, imm(7));
        let senders: Vec<_> = (0..2)
            .map(|_| {
                let ch = Arc::clone(&ch);
                spawn(Box::new(move || {
                    chan_send(&ch, crate::fai_box_int(i64::MAX));
                    imm(1)
                }))
            })
            .collect();
        wait_for_channel_senders(&ch, 2);
        chan_close(&ch);
        let result =
            block_on(Box::new(move || imm(senders.iter().map(|h| of_imm(await_handle(h))).sum())));
        assert_eq!(result, imm(2));
        assert_eq!(chan_recv(&ch), Some(imm(7)));
        assert_eq!(chan_recv(&ch), None);
        assert!(ch.state.lock().unwrap().send_waiters.is_empty());
        drop(ch);
        assert_eq!(crate::live_count(), base);
    }

    #[test]
    fn channel_close_twice_preserves_buffered_order() {
        let ch = channel(2);
        chan_send(&ch, imm(1));
        chan_send(&ch, imm(2));
        chan_close(&ch);
        chan_close(&ch);
        assert_eq!(chan_recv(&ch), Some(imm(1)));
        assert_eq!(chan_recv(&ch), Some(imm(2)));
        assert_eq!(chan_recv(&ch), None);
        chan_send(&ch, imm(3));
        assert_eq!(chan_recv(&ch), None);
    }

    #[test]
    fn channel_close_racing_cancellation_releases_pending_payload_once() {
        let _guard = crate::tests::lock();
        let base = crate::live_count();
        let ch = channel(1);
        chan_send(&ch, imm(7));
        let sender = {
            let ch = Arc::clone(&ch);
            spawn(Box::new(move || {
                chan_send(&ch, crate::fai_box_int(i64::MAX));
                imm(1)
            }))
        };
        wait_for_channel_senders(&ch, 1);
        let canceller = {
            let sender = Arc::clone(&sender);
            std::thread::spawn(move || cancel_handle(&sender))
        };
        chan_close(&ch);
        canceller.join().unwrap();
        assert_eq!(block_on(Box::new(move || await_handle(&sender))), imm(1));
        assert_eq!(chan_recv(&ch), Some(imm(7)));
        assert_eq!(chan_recv(&ch), None);
        drop(ch);
        assert_eq!(crate::live_count(), base);
    }

    #[test]
    fn channel_multiple_producers() {
        // Several producers feed one consumer over a bounded channel; the consumer
        // drains the exact total count (no close needed).
        const PRODUCERS: i64 = 5;
        const PER: i64 = 20;
        let r = block_on(Box::new(|| {
            scope(Box::new(|nursery| {
                let ch = channel(4);
                for _ in 0..PRODUCERS {
                    let ch = Arc::clone(&ch);
                    let _ = spawn_in(
                        &nursery,
                        Box::new(move || {
                            for i in 1..=PER {
                                chan_send(&ch, imm(i));
                            }
                            imm(0)
                        }),
                    );
                }
                let mut total = 0;
                for _ in 0..(PRODUCERS * PER) {
                    if let Some(v) = chan_recv(&ch) {
                        total += of_imm(v);
                    }
                }
                imm(total)
            }))
        }));
        assert_eq!(of_imm(r), PRODUCERS * (1..=PER).sum::<i64>());
    }

    #[test]
    fn channel_close_wakes_multiple_consumers() {
        // Two consumers drain until the channel is closed and empty; `close` wakes
        // any parked on an empty channel so they observe the end.
        use std::sync::atomic::{AtomicI64, Ordering};
        static TOTAL: AtomicI64 = AtomicI64::new(0);
        TOTAL.store(0, Ordering::SeqCst);
        block_on(Box::new(|| {
            scope(Box::new(|nursery| {
                let ch = channel(4);
                for _ in 0..2 {
                    let ch = Arc::clone(&ch);
                    let _ = spawn_in(
                        &nursery,
                        Box::new(move || {
                            while let Some(v) = chan_recv(&ch) {
                                TOTAL.fetch_add(of_imm(v), Ordering::SeqCst);
                            }
                            imm(0)
                        }),
                    );
                }
                for i in 1..=100 {
                    chan_send(&ch, imm(i));
                }
                chan_close(&ch);
                imm(0)
            }))
        }));
        assert_eq!(TOTAL.load(Ordering::SeqCst), (1..=100).sum::<i64>());
    }

    #[test]
    fn run_blocking_returns_its_result() {
        // A task offloads blocking work and gets its result back after parking.
        let r = block_on(Box::new(|| {
            let v: i64 = run_blocking(Box::new(|| 6 * 7));
            imm(v)
        }));
        assert_eq!(of_imm(r), 42);
    }

    #[test]
    fn blocking_work_does_not_consume_a_worker() {
        // More simultaneously-blocking tasks than workers: each parks its task and
        // runs on the blocking pool. A shared barrier releases only once *every*
        // task is blocked at it at the same time, so this completes only because a
        // blocking op does not occupy its worker — were blocking to run on the
        // worker, at most `worker_count()` tasks could block at once and the
        // barrier (needing them all) would deadlock.
        use std::sync::Barrier;
        let n = worker_count() + 4;
        let barrier = Arc::new(Barrier::new(n));
        let r = block_on(Box::new(move || {
            scope(Box::new(move |nursery| {
                let handles: Vec<_> = (0..n)
                    .map(|_| {
                        let b = Arc::clone(&barrier);
                        spawn_in(
                            &nursery,
                            Box::new(move || {
                                let v: i64 = run_blocking(Box::new(move || {
                                    b.wait();
                                    1
                                }));
                                imm(v)
                            }),
                        )
                    })
                    .collect();
                let mut sum = 0;
                for h in &handles {
                    sum += of_imm(await_handle(h));
                }
                imm(sum)
            }))
        }));
        assert_eq!(of_imm(r), (worker_count() + 4) as i64);
    }

    #[test]
    fn worker_count_uses_a_positive_override() {
        // A positive `FAI_WORKERS` is taken verbatim.
        assert_eq!(worker_count_from(Some("1")), 1);
        assert_eq!(worker_count_from(Some("4")), 4);
        assert_eq!(worker_count_from(Some("64")), 64);
    }

    #[test]
    fn worker_count_falls_back_to_available_parallelism() {
        // Absent, non-numeric, zero, or negative override → the host parallelism
        // (cgroup-/affinity-aware on Linux), which is always at least 1.
        let host = worker_count_from(None);
        assert!(host >= 1, "available parallelism is at least one");
        assert_eq!(worker_count_from(Some("0")), host, "zero is not a valid worker count");
        assert_eq!(worker_count_from(Some("-2")), host, "a negative override is ignored");
        assert_eq!(worker_count_from(Some("abc")), host, "a non-numeric override is ignored");
        assert_eq!(worker_count_from(Some("")), host, "an empty override is ignored");
    }

    #[test]
    fn cancel_unblocks_a_parked_channel_recv() {
        // A task blocked receiving on an empty, never-closed channel would park
        // forever; cancelling it makes `recv` return `None` so it unwinds. `block_on`
        // reaching quiescence at all proves the cancelled task finished.
        use std::sync::atomic::{AtomicI64, Ordering};
        static OUTCOME: AtomicI64 = AtomicI64::new(0);
        OUTCOME.store(0, Ordering::SeqCst);
        block_on(Box::new(|| {
            scope(Box::new(|nursery| {
                let ch = channel(1);
                let child = {
                    let ch = Arc::clone(&ch);
                    spawn_in(
                        &nursery,
                        Box::new(move || {
                            match chan_recv(&ch) {
                                None => OUTCOME.store(1, Ordering::SeqCst),
                                Some(v) => {
                                    crate::fai_drop(v);
                                    OUTCOME.store(2, Ordering::SeqCst);
                                }
                            }
                            imm(0)
                        }),
                    )
                };
                cancel_handle(&child);
                imm(0)
            }))
        }));
        assert_eq!(
            OUTCOME.load(Ordering::SeqCst),
            1,
            "cancelled recv returned None and the task unwound"
        );
    }

    #[test]
    fn cancel_propagates_to_a_descendant_task() {
        // Cancelling a parent cancels its whole subtree: the grandchild, blocked on a
        // never-ready channel, is unblocked too (downward propagation). Whether the
        // grandchild is spawned before or after the cancel, it ends up cancelled (the
        // register-under-a-cancelled-parent path closes that race).
        use std::sync::atomic::{AtomicI64, Ordering};
        static REACHED: AtomicI64 = AtomicI64::new(0);
        REACHED.store(0, Ordering::SeqCst);
        block_on(Box::new(|| {
            scope(Box::new(|nursery| {
                let parent = spawn_in(
                    &nursery,
                    Box::new(|| {
                        scope(Box::new(|inner| {
                            let gc = spawn_in(
                                &inner,
                                Box::new(|| {
                                    let ch = channel(1);
                                    if chan_recv(&ch).is_none() {
                                        REACHED.fetch_add(1, Ordering::SeqCst);
                                    }
                                    imm(0)
                                }),
                            );
                            await_handle(&gc)
                        }))
                    }),
                );
                cancel_handle(&parent);
                imm(0)
            }))
        }));
        assert_eq!(
            REACHED.load(Ordering::SeqCst),
            1,
            "the grandchild was cancelled via downward propagation"
        );
    }
}
