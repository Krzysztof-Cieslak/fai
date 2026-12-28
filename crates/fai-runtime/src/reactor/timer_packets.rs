//! Monotonic deadlines for completely materialized, explicitly delayed writes.
//! A registration has one owner until expiry or cancellation. The reader
//! retains its original chunks to recover from a partial nonblocking write.
use super::{NetObject, Parked, scheduler, shared_waits, wake_worker_poll};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const EMPTY: u64 = u64::MAX;
// Any one expiry group fits into the worker's normal TCP batch.
const BATCH: usize = 32;
const _: () = assert!(BATCH <= super::small_writes::BATCH);
const BOUND: usize = 65536;

pub(super) struct Packet {
    pub(super) task: Parked,
    pub(super) socket: Arc<NetObject>,
    pub(super) data: Box<[u8]>,
}

type Key = (u64, u64);

#[derive(Default)]
struct Queue {
    entries: BTreeMap<Key, Packet>,
    sequence: u64,
}

#[repr(align(64))]
struct Lane {
    first: AtomicU64,
    queue: Mutex<Queue>,
}

impl Lane {
    fn refresh(&self, queue: &Queue) {
        self.first.store(
            queue.entries.first_key_value().map_or(EMPTY, |((deadline, _), _)| *deadline),
            Ordering::Release,
        );
    }
}

struct Deadlines {
    origin: Instant,
    lanes: Box<[Lane]>,
}

impl Deadlines {
    fn create() -> Self {
        let n = scheduler::timer_queue_count();
        Self {
            origin: Instant::now(),
            lanes: (0..n)
                .map(|_| Lane { first: AtomicU64::new(EMPTY), queue: Mutex::new(Queue::default()) })
                .collect(),
        }
    }

    fn elapsed(&self) -> u64 {
        self.origin.elapsed().as_nanos().try_into().unwrap_or(EMPTY)
    }
}

static DATES: OnceLock<Deadlines> = OnceLock::new();

pub(super) struct Ticket {
    lane: &'static Lane,
    key: Key,
}

impl Ticket {
    // If an expiry has already claimed the packet, only its completion
    // can retire it. A late cancellation must still join that operation.
    pub(super) fn retract(&self) -> bool {
        let packet = {
            let mut q = self.lane.queue.lock().expect("pending responses");
            let removed = q.entries.remove(&self.key);
            self.lane.refresh(&q);
            removed
        };
        packet.is_some()
    }
}

pub(super) fn register(ms: i64, socket: &Arc<NetObject>, data: Box<[u8]>) -> Option<Ticket> {
    if ms <= 0
        || data.is_empty()
        || data.len() > super::small_writes::SEND_LIMIT
        || !shared_waits()
        || scheduler::is_cancelled()
    {
        return None;
    }
    let clock = DATES.get_or_init(Deadlines::create);
    let delay = (ms as u64).checked_mul(1_000_000)?;
    let deadline = clock.elapsed().checked_add(delay)?;
    if deadline == EMPTY {
        return None;
    }
    let lane = &clock.lanes[scheduler::worker_index() % clock.lanes.len()];
    let (key, earlier) = {
        let mut q = lane.queue.lock().expect("pending responses");
        if q.entries.len() >= BOUND / clock.lanes.len() {
            return None;
        }
        let key = (deadline, q.sequence);
        q.sequence = q.sequence.checked_add(1)?;
        let earlier = deadline < lane.first.load(Ordering::Relaxed);
        scheduler::begin_send();
        let task = scheduler::current_parked();
        let previous = q.entries.insert(key, Packet { task, socket: Arc::clone(socket), data });
        assert!(previous.is_none());
        if earlier {
            lane.refresh(&q);
        }
        (key, earlier)
    };
    if earlier {
        wake_worker_poll();
    }
    Some(Ticket { lane, key })
}

pub(super) fn next() -> Option<Duration> {
    let clock = DATES.get()?;
    let first = clock.lanes.iter().map(|lane| lane.first.load(Ordering::Acquire)).min()?;
    (first != EMPTY).then(|| Duration::from_nanos(first.saturating_sub(clock.elapsed())))
}

fn take(idx: usize, clock: &Deadlines, jobs: &mut Vec<Packet>, now: u64) {
    let lane = &clock.lanes[idx];
    if lane.first.load(Ordering::Acquire) > now {
        return;
    }
    let Ok(mut q) = lane.queue.try_lock() else { return };
    while jobs.len() < BATCH {
        let Some(entry) = q.entries.first_entry() else { break };
        if entry.key().0 > now {
            break;
        }
        jobs.push(entry.remove());
    }
    lane.refresh(&q);
}

pub(crate) fn service(id: usize, peer: usize, scan: bool) -> bool {
    let Some(clock) = DATES.get() else {
        return false;
    };
    let now = clock.elapsed();
    let n = clock.lanes.len();
    let mut jobs = Vec::new();
    if scan {
        // An idle worker can cover a peer held in an arbitrary callback.
        for offset in 0..n {
            take((id + offset) % n, clock, &mut jobs, now);
            if !jobs.is_empty() {
                break;
            }
        }
    } else {
        // Give every lane a turn under a continuously runnable workload.
        if peer.is_multiple_of(4) {
            take((id + peer / 4) % n, clock, &mut jobs, now);
        }
        if jobs.is_empty() {
            take(id % n, clock, &mut jobs, now);
        }
    }
    if jobs.is_empty() {
        return false;
    }
    super::small_writes::send_due(jobs);
    true
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::reactor::tests::{connected_pair, run_driver};
    use crate::reactor::{IoSource, UNWATCHED};
    use std::io::Read;

    #[test]
    fn sender_cannot_complete_ahead_of_its_deadline() {
        run_driver("packet-clock:normal", 4);
    }

    #[test]
    fn a_spurious_wake_keeps_the_deadline_and_payload() {
        run_driver("packet-clock:early", 2);
    }

    #[test]
    fn a_peer_completes_the_probe_while_the_owner_is_held() {
        run_driver("packet-clock:held", 2);
    }

    #[test]
    fn cancelling_a_long_timer_retracts_the_packet() {
        run_driver("packet-clock:cancel", 4);
    }

    #[test]
    fn oversized_deadline_uses_ordinary_sleep() {
        run_driver("packet-clock:range", 2);
    }

    #[test]
    fn a_sole_worker_keeps_ordinary_sleep() {
        run_driver("packet-clock:single", 1);
    }

    #[test]
    fn nonpositive_durations_keep_the_supplied_method() {
        run_driver("packet-clock:zero", 4);
    }

    #[test]
    fn the_last_free_deadline_can_be_retracted_and_reused() {
        run_driver("packet-clock:capacity", 4);
    }

    #[test]
    fn the_sequence_limit_preserves_the_task_and_all_earlier_entries() {
        run_driver("packet-clock:sequence", 2);
    }

    #[test]
    fn one_expiry_pass_stops_at_the_batch_limit_and_releases_each_socket() {
        run_driver("packet-clock:batch", 4);
    }

    fn boundary(mode: &str) {
        let (stream, mut peer) = connected_pair();
        peer.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let case = mode.to_owned();
        let status = scheduler::block_on(Box::new(move || {
            let _ = crate::reactor::reactor();
            assert!(shared_waits());
            let socket = Arc::new(NetObject::Conn {
                sock: Mutex::new(stream),
                src: IoSource::new(UNWATCHED),
            });
            let clock = DATES.get_or_init(Deadlines::create);
            let n = scheduler::worker_index() % clock.lanes.len();
            let lane = &clock.lanes[n];
            let count = match case.as_str() {
                "capacity" => BOUND / clock.lanes.len(),
                "sequence" => 1,
                "batch" => BATCH + 1,
                _ => unreachable!(),
            };
            let future = clock.elapsed() + 3_600_000_000_000;
            {
                let mut q = lane.queue.lock().unwrap();
                assert!(q.entries.is_empty());
                for i in 0..count {
                    let packet = Packet {
                        task: scheduler::idle_waiter(),
                        socket: Arc::clone(&socket),
                        data: Box::from((i as u64).to_le_bytes()),
                    };
                    q.entries.insert((future, i as u64), packet);
                }
                q.sequence = if case == "sequence" { u64::MAX } else { count as u64 };
                lane.refresh(&q);
            }
            if case == "batch" {
                let mut claimed = Vec::new();
                take(n, clock, &mut claimed, future - 1);
                assert!(claimed.is_empty());
                take(n, clock, &mut claimed, future);
                assert_eq!(claimed.len(), BATCH);
                for (index, p) in claimed.iter().enumerate() {
                    assert_eq!(&*p.data, &(index as u64).to_le_bytes());
                    assert!(!Ticket { lane, key: (future, index as u64) }.retract());
                }
                assert_eq!(lane.first.load(Ordering::Acquire), future);
                claimed.clear();
                take(n, clock, &mut claimed, future);
                assert_eq!(claimed.len(), 1);
                assert_eq!(&*claimed[0].data, &(BATCH as u64).to_le_bytes());
            } else {
                assert!(register(60_000, &socket, Box::from(*b"abc")).is_none());
                assert_eq!(Arc::strong_count(&socket), count + 1);
                assert_eq!(lane.first.load(Ordering::Acquire), future);
                if case == "capacity" {
                    assert!(Ticket { lane, key: (future, 0) }.retract());
                    let one = register(60_000, &socket, Box::from(*b"replacement")).unwrap();
                    assert_eq!(lane.first.load(Ordering::Acquire), one.key.0);
                    assert!(one.retract());
                    assert!(!one.retract());
                    assert_eq!(lane.first.load(Ordering::Acquire), future);
                }
                let mut q = lane.queue.lock().unwrap();
                q.entries.clear();
                lane.refresh(&q);
            }
            assert_eq!(Arc::strong_count(&socket), 1);
            assert!(next().is_none());
            crate::FAI_UNIT
        }));
        assert_eq!(status, crate::FAI_UNIT);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn a_cancelled_packet_claimed_by_the_sender_does_not_reach_the_socket() {
        run_driver("packet-clock:claimed-cancel", 4);
    }

    #[test]
    fn a_refused_send_after_expiry_uses_the_original_response_exactly_once() {
        run_driver("packet-clock:claimed-retry", 2);
    }

    fn after_claim(cancel: bool) {
        let (stream, mut peer) = connected_pair();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (claimed, observed) = std::sync::mpsc::channel();
        let (release, resume) = std::sync::mpsc::channel();
        let task = scheduler::spawn(Box::new(move || {
            let _ = crate::reactor::reactor();
            let socket = Arc::new(NetObject::Conn {
                sock: Mutex::new(stream),
                src: IoSource::new(UNWATCHED),
            });
            let ticket = register(60_000, &socket, Box::from(*b"abc")).unwrap();
            let clock = DATES.get().unwrap();
            let lane = scheduler::worker_index() % clock.lanes.len();
            // A controlled expiry step removes the entry under its lock.
            // The ordinary periodic pass cannot take this distant deadline.
            let mut jobs = Vec::new();
            take(lane, clock, &mut jobs, ticket.key.0);
            assert_eq!(jobs.len(), 1);
            assert!(!ticket.retract());
            assert_eq!(scheduler::send_result(), None);
            claimed.send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(5)).unwrap();
            if cancel {
                assert!(scheduler::is_cancelled());
                crate::reactor::small_writes::send_due(jobs);
                assert_eq!(scheduler::send_result(), Some(-libc::ECANCELED));
            } else {
                // Inject the same refusal as an unsupported send completion.
                let packet = jobs.pop().unwrap();
                drop(packet.task.complete_send(-libc::EPERM));
                let result = scheduler::send_result().unwrap();
                crate::reactor::read_driver::tests::finish_timed(&socket, result);
            }
            assert!(!ticket.retract());
            assert_eq!(Arc::strong_count(&socket), 1);
            assert!(next().is_none());
            crate::FAI_UNIT
        }));
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        if cancel {
            scheduler::cancel_handle(&task);
        }
        release.send(()).unwrap();
        let joined = scheduler::block_on(Box::new(move || scheduler::await_handle(&task)));
        assert_eq!(joined, crate::FAI_UNIT);
        let mut bytes = Vec::new();
        peer.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes.as_slice(), if cancel { b"".as_slice() } else { b"abc".as_slice() });
    }

    pub(in crate::reactor) fn exercise(mode: &str) {
        if matches!(mode, "claimed-cancel" | "claimed-retry") {
            return after_claim(mode == "claimed-cancel");
        }
        if matches!(mode, "capacity" | "sequence" | "batch") {
            return boundary(mode);
        }

        let (stream, mut peer) = connected_pair();
        peer.set_read_timeout(Some(Duration::from_secs(6))).unwrap();
        let cancel = mode == "cancel";
        let held = mode == "held";
        let early = mode == "early";
        let range = mode == "range";
        let single = mode == "single";
        let zero = mode == "zero";
        let ms = if cancel {
            3600000
        } else if early {
            75
        } else {
            15
        };
        let (issued, wait) = std::sync::mpsc::channel();

        let task = scheduler::spawn(Box::new(move || {
            let _ = crate::reactor::reactor();
            let socket = Arc::new(NetObject::Conn {
                sock: Mutex::new(stream),
                src: IoSource::new(UNWATCHED),
            });
            let now = Instant::now();
            if single || range || zero {
                let delay = if range {
                    i64::MAX
                } else if zero {
                    0
                } else {
                    ms
                };
                assert!(register(delay, &socket, Box::from(*b"abc")).is_none());
                return crate::FAI_UNIT;
            }
            let ticket = register(ms, &socket, Box::from(*b"abc")).expect("eligible deadline");
            issued.send((scheduler::current_parked(), now)).unwrap();
            if held {
                // A peer must claim the registration and publish a result
                // while this worker is still inside the callback. A host
                // without a ring can legitimately request an ordinary send.
                let until = Instant::now() + Duration::from_secs(5);
                while scheduler::send_result().is_none() {
                    assert!(Instant::now() < until, "no peer serviced the pending packet");
                    std::thread::yield_now();
                }
            }
            loop {
                if scheduler::is_cancelled() {
                    assert!(cancel);
                    assert!(ticket.retract());
                    assert!(!ticket.retract());
                    break;
                }
                if let Some(outcome) = scheduler::send_result() {
                    crate::reactor::read_driver::tests::finish_timed(&socket, outcome);
                    assert!(!ticket.retract());
                    assert!(now.elapsed() >= Duration::from_millis(ms as u64));
                    break;
                }
                scheduler::park();
            }
            crate::FAI_UNIT
        }));
        if !range && !single && !zero {
            let (p, t) = wait.recv_timeout(Duration::from_secs(6)).unwrap();
            if early {
                scheduler::unpark(p);
            }
            if cancel {
                scheduler::cancel_handle(&task);
            } else {
                let mut buf = [0; 3];
                peer.read_exact(&mut buf).unwrap();
                assert_eq!(&buf, b"abc");
                assert!(t.elapsed() >= Duration::from_millis(ms as u64));
            }
        }
        let result = scheduler::block_on(Box::new(move || scheduler::await_handle(&task)));
        assert_eq!(result, crate::FAI_UNIT);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        assert!(next().is_none());
    }
}
