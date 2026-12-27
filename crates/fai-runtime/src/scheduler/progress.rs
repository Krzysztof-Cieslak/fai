//! A worker can take a batch from the shared queue and stay inside its
//! first callback. Peers with a steady supply of runnable work never reach
//! the ordinary idle steal. Give them a bounded check at readiness polls.

use super::{Injector, Scheduler, Stealer, WorkerSlot, notify};
use std::sync::atomic::Ordering;

const TRANSFER: usize = 32;

pub(super) struct Watch {
    owner: usize,
    peer: usize,
    turn: usize,
    observed: usize,
}

impl Watch {
    pub(super) fn new(owner: usize) -> Self {
        Self { owner, peer: owner, turn: 0, observed: 0 }
    }

    pub(super) fn check(&mut self, sched: &Scheduler) {
        let moved = self.redistribute(sched.slots(), &sched.stealers, &sched.injector);
        if moved != 0 {
            // A poller may have checked both queues during the transfer.
            notify(sched, moved);
        }
    }

    fn redistribute<T>(
        &mut self,
        slots: &[WorkerSlot],
        queues: &[Stealer<T>],
        shared: &Injector<T>,
    ) -> usize {
        // Each counter has one writer. Give the peer two poll intervals
        // between observations. A stale or wrapped sample can only cause
        // an extra steal: the deque itself transfers ownership.
        self.turn = self.turn.wrapping_add(1);
        slots[self.owner].turn.store(self.turn, Ordering::Relaxed);
        if self.turn.is_multiple_of(2) {
            return 0;
        }
        let previous = self.peer;
        let stalled =
            previous != self.owner && self.observed == slots[previous].turn.load(Ordering::Relaxed);
        self.peer = next_peer(self.owner, previous, queues.len());
        self.observed = slots[self.peer].turn.load(Ordering::Relaxed);
        if !stalled || queues[previous].is_empty() {
            return 0;
        }
        let mut moved = 0;
        while moved < TRANSFER {
            let Some(task) = queues[previous].steal().success() else { break };
            shared.push(task);
            moved += 1;
        }
        moved
    }
}

fn next_peer(owner: usize, peer: usize, workers: usize) -> usize {
    debug_assert!(workers >= 2);
    let next = (peer + 1) % workers;
    if next == owner { (next + 1) % workers } else { next }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_deque::Worker;

    #[test]
    fn an_occupied_peers_last_task_follows_older_shared_work() {
        let slots = [WorkerSlot::default(), WorkerSlot::default()];
        let shared = Injector::new();
        let local = Worker::new_fifo();
        let peer = Worker::new_fifo();
        let queues = [local.stealer(), peer.stealer()];
        let mut watch = Watch::new(0);
        shared.push(1);
        peer.push(2);
        assert_eq!(watch.redistribute(&slots, &queues, &shared), 0);
        assert_eq!(watch.redistribute(&slots, &queues, &shared), 0);
        assert_eq!(watch.redistribute(&slots, &queues, &shared), 1);
        assert!(peer.is_empty());
        assert_eq!(shared.steal().success(), Some(1));
        assert_eq!(shared.steal().success(), Some(2));
    }

    #[test]
    fn a_peer_making_progress_keeps_its_queue() {
        let slots = [WorkerSlot::default(), WorkerSlot::default()];
        let shared = Injector::new();
        let local = Worker::new_fifo();
        let peer = Worker::new_fifo();
        let queues = [local.stealer(), peer.stealer()];
        let mut watch = Watch::new(0);
        peer.push(1);
        for turn in 0..16 {
            slots[1].turn.store(turn, Ordering::Relaxed);
            assert_eq!(watch.redistribute(&slots, &queues, &shared), 0);
        }
        assert_eq!(peer.pop(), Some(1));
        assert!(shared.is_empty());
    }

    #[test]
    fn an_idle_thief_can_take_the_observed_work_before_the_check() {
        let slots = [WorkerSlot::default(), WorkerSlot::default()];
        let shared = Injector::new();
        let local = Worker::new_fifo();
        let peer = Worker::new_fifo();
        let queues = [local.stealer(), peer.stealer()];
        let mut watch = Watch::new(0);
        peer.push(1);
        assert_eq!(watch.redistribute(&slots, &queues, &shared), 0);
        assert_eq!(queues[1].steal().success(), Some(1));
        assert_eq!(watch.redistribute(&slots, &queues, &shared), 0);
        assert_eq!(watch.redistribute(&slots, &queues, &shared), 0);
        assert!(shared.is_empty());
    }

    #[test]
    fn the_observing_worker_can_wrap_its_turn_counter() {
        let slots = [WorkerSlot::default(), WorkerSlot::default()];
        let shared = Injector::new();
        let local = Worker::new_fifo();
        let peer = Worker::new_fifo();
        let queues = [local.stealer(), peer.stealer()];
        let mut watch = Watch::new(0);
        watch.turn = usize::MAX - 1;
        peer.push(1);
        assert_eq!(watch.redistribute(&slots, &queues, &shared), 0);
        assert_eq!(watch.redistribute(&slots, &queues, &shared), 0);
        assert_eq!(slots[0].turn.load(Ordering::Relaxed), 0);
        assert_eq!(watch.redistribute(&slots, &queues, &shared), 1);
        assert_eq!(shared.steal().success(), Some(1));
        assert!(peer.is_empty());
    }

    mod proptests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn every_other_worker_is_considered_once(workers in 2..128usize, index in any::<usize>()) {
                let owner = index % workers;
                let mut peer = owner;
                let mut seen = vec![false; workers];
                for _ in 1..workers {
                    peer = next_peer(owner, peer, workers);
                    prop_assert_ne!(peer, owner);
                    prop_assert!(!seen[peer]);
                    seen[peer] = true;
                }
                prop_assert_eq!(next_peer(owner, peer, workers), next_peer(owner, owner, workers));
            }

            #[test]
            fn occupied_peers_drain_in_order_under_shared_pressure(
                workers in 2..9usize, index in any::<usize>(), count in 1..=2*TRANSFER+1,
                initial in any::<usize>(),
            ) {
                let owner = index % workers;
                let slots: Vec<_> = (0..workers).map(|_| WorkerSlot::default()).collect();
                let locals: Vec<_> = (0..workers).map(|_| Worker::new_fifo()).collect();
                let queues: Vec<_> = locals.iter().map(Worker::stealer).collect();
                let shared = Injector::new();
                shared.push((owner, 0));
                for (peer, queue) in locals.iter().enumerate() {
                    if peer != owner {
                        for n in 0..count { queue.push((peer, n)); }
                    }
                }
                let mut watch = Watch::new(owner);
                watch.turn = initial;
                let mut moved = 0;
                for _ in 0..2+2*(workers-1)*count.div_ceil(TRANSFER) {
                    let n = watch.redistribute(&slots, &queues, &shared);
                    prop_assert!(n <= TRANSFER);
                    moved += n;
                }
                prop_assert_eq!(moved, count*(workers-1));
                prop_assert!(locals.iter().all(Worker::is_empty));
                prop_assert_eq!(shared.steal().success(), Some((owner, 0)));
                let mut expected = vec![0; workers];
                for _ in 0..moved {
                    let (peer, n) = shared.steal().success().unwrap();
                    prop_assert_ne!(peer, owner);
                    prop_assert_eq!(n, expected[peer]);
                    expected[peer] += 1;
                }
            }
        }
    }
}
