//! A completed timed write only needs to resume its reader. Keep those
//! readers in a separate FIFO so work on a current request can make
//! progress while a large group of timers expires.
use super::{
    Arc, Cell, Deque, Injector, OnceLock, Parked, Scheduler, Steal, Task, notify, scheduler,
};

static SENT: OnceLock<Injector<Arc<Task>>> = OnceLock::new();

pub(super) fn pending() -> bool {
    SENT.get().is_some_and(|q| !q.is_empty())
}

fn publish<T>(
    ordinary: &Injector<T>,
    sent: &OnceLock<Injector<T>>,
    jobs: impl Iterator<Item = (T, bool)>,
) -> usize {
    let mut count = 0;
    for (task, complete) in jobs {
        // A short or refused write still owes the caller a result.
        // It must retain the ordinary path, including backpressure.
        if complete {
            sent.get_or_init(Injector::new).push(task);
        } else {
            ordinary.push(task);
        }
        count += 1;
    }
    count
}

/// The completion word is published before the corresponding task.
pub(crate) fn after_send(jobs: impl Iterator<Item = (Parked, bool)>) {
    let sched = scheduler();
    let count = publish(&sched.injector, &SENT, jobs.map(|(task, sent)| (task.0, sent)));
    notify(sched, count);
}

// A sleep followed by a queued write normally takes two resumptions.
// Delivering on the timer combines them. Charge that reader two units
// at a refill, giving the other ready tasks their usual share. Limit
// either queue's wait even if the other has a much larger backlog.
const UNITS: u128 = 2;
const SCALE: u32 = 1 << 16;
const MIN: u32 = SCALE / super::POLL_INTERVAL as u32;

fn next(credit: u32, ordinary: usize, sent: usize) -> (bool, u32) {
    if ordinary == 0 || sent == 0 {
        return (sent != 0, credit);
    }
    let size = ordinary as u128 * UNITS + sent as u128;
    let step = ((sent as u128 * SCALE as u128 + size / 2) / size) as u32;
    let sum = credit + step.clamp(MIN, SCALE - MIN);
    (sum >= SCALE, sum % SCALE)
}

// Only a scheduler worker accesses this state, between task turns.
// Spread the initial credits so workers need not refill in lockstep.
thread_local! {
    static CREDIT:Cell<u32>=Cell::new(
        (super::worker_index()as u128*SCALE as u128/super::pool_size()as u128)as u32);
}

fn choose<T>(
    ordinary: &Injector<T>,
    sent: &Injector<T>,
    local: &Deque<T>,
    credit: &Cell<u32>,
) -> Steal<T> {
    let (after, balance) = next(credit.get(), ordinary.len(), sent.len());
    let (first, other) = if after { (sent, ordinary) } else { (ordinary, sent) };
    // Queue lengths are only hints. A concurrent refill can drain one
    // or both queues. The steal itself is the only ownership transfer.
    match first.steal_batch_and_pop(local) {
        Steal::Empty => other.steal_batch_and_pop(local),
        Steal::Retry => Steal::Retry,
        Steal::Success(task) => {
            credit.set(balance);
            Steal::Success(task)
        }
    }
}

pub(super) fn take(sched: &Scheduler, local: &Deque<Arc<Task>>) -> Steal<Arc<Task>> {
    if let Some(sent) = SENT.get()
        && !sent.is_empty()
    {
        CREDIT.with(|credit| choose(&sched.injector, sent, local, credit))
    } else {
        sched.injector.steal_batch_and_pop(local)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unfinished_group_does_not_install_the_extra_queue() {
        let regular = Injector::new();
        let sent = OnceLock::new();
        assert_eq!(publish(&regular, &sent, [(1, false), (2, false)].into_iter()), 2);
        assert!(sent.get().is_none());
        assert_eq!(regular.steal().success(), Some(1));
        assert_eq!(regular.steal().success(), Some(2));
    }

    #[test]
    fn only_complete_writes_change_queue_and_both_keep_fifo_order() {
        let regular = Injector::new();
        let sent = OnceLock::new();
        let group = [(1, true), (2, false), (3, true), (4, false), (5, true)];
        assert_eq!(publish(&regular, &sent, group.into_iter()), 5);
        assert_eq!(regular.steal().success(), Some(2));
        assert_eq!(regular.steal().success(), Some(4));
        let done = sent.get().unwrap();
        assert_eq!(done.steal().success(), Some(1));
        assert_eq!(done.steal().success(), Some(3));
        assert_eq!(done.steal().success(), Some(5));
        assert!(regular.is_empty() && done.is_empty());
    }

    #[test]
    fn no_work_is_reserved_for_an_empty_queue() {
        let regular = Injector::new();
        let sent = Injector::new();
        let local = Deque::new_fifo();
        let credit = Cell::new(SCALE - 1);
        regular.push(1);
        assert_eq!(choose(&regular, &sent, &local, &credit).success(), Some(1));
        sent.push(2);
        credit.set(0);
        assert_eq!(choose(&regular, &sent, &local, &credit).success(), Some(2));
        assert!(matches!(choose(&regular, &sent, &local, &credit), Steal::Empty));
    }

    #[test]
    fn a_steady_backlog_observes_the_relative_cost() {
        let mut credit = 0;
        let mut completed = 0;
        for _ in 0..3000 {
            let (chosen, rest) = next(credit, 512, 512);
            completed += u32::from(chosen);
            credit = rest;
        }
        assert!(completed.abs_diff(1000) <= 1);
    }

    #[test]
    fn offers_of_the_largest_possible_size_cannot_overflow() {
        let mut credit = SCALE - 1;
        let mut selected = 0;
        for _ in 0..super::super::POLL_INTERVAL {
            let (now, after) = next(credit, usize::MAX, 1);
            credit = after;
            selected += usize::from(now);
        }
        assert_eq!(selected, 1);
    }

    #[test]
    fn stealing_a_batch_transfers_each_owner_once() {
        let regular = Injector::new();
        let done = OnceLock::new();
        let owners: Vec<Arc<usize>> = (0..8192).map(Arc::new).collect();
        publish(&regular, &done, owners.iter().map(|x| (Arc::clone(x), (**x).is_multiple_of(3))));
        let sent = done.get().unwrap();
        let mut seen = std::thread::scope(|s| {
            let workers: Vec<_> = (0..4)
                .map(|i| {
                    let ordinary = &regular;
                    s.spawn(move || {
                        let local: Deque<Arc<usize>> = Deque::new_fifo();
                        let phase = Cell::new(i * SCALE / 4);
                        let mut ids = Vec::new();
                        loop {
                            if let Some(owner) = local.pop() {
                                ids.push(*owner);
                                continue;
                            }
                            match choose(ordinary, sent, &local, &phase) {
                                Steal::Retry => continue,
                                Steal::Empty => break,
                                Steal::Success(task) => ids.push(*task),
                            }
                        }
                        ids
                    })
                })
                .collect();
            workers.into_iter().flat_map(|h| h.join().unwrap()).collect::<Vec<_>>()
        });
        seen.sort_unstable();
        assert_eq!(seen, (0..8192).collect::<Vec<_>>());
        assert!(owners.iter().all(|x| Arc::strong_count(x) == 1));
    }

    mod proptests {
        use super::*;
        use proptest::prelude::*;
        proptest! {
            #[test]
            fn both_backlogs_are_served_within_the_refill_bound(
                start in 0..SCALE,
                ordinary in 1usize..=usize::MAX,
                sent in 1usize..=usize::MAX
            ){
                let mut balance=start;
                let mut served=[false;2];
                for _ in 0..super::super::super::POLL_INTERVAL{
                    let (pick,after)=next(balance,ordinary,sent);
                    prop_assert!(after<SCALE);
                    served[usize::from(pick)]=true;
                    balance=after;
                }
                prop_assert_eq!(served,[true,true]);
            }
        }
    }
}
