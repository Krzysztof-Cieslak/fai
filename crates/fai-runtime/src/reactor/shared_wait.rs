//! Idle Linux workers wait on the reactor's epoll descriptor. Each has
//! private event storage, so unrelated connections can wake different
//! workers without sending the whole group through a single thread.

use super::{Parked, Reactor, deliver, next_timeout, publish};
use crate::scheduler;
use std::cell::RefCell;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

fn timeout(duration: Option<Duration>) -> i32 {
    duration.map_or(-1, |d| i32::try_from(d.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX))
}

fn directions(bits: i32) -> (bool, bool) {
    let both = libc::EPOLLHUP | libc::EPOLLERR;
    (bits & (both | libc::EPOLLIN | libc::EPOLLRDHUP) != 0, bits & (both | libc::EPOLLOUT) != 0)
}

struct Scratch {
    events: [libc::epoll_event; 256],
    ready: Vec<Parked>,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = const { RefCell::new(Scratch {
        events: [libc::epoll_event { events: 0, u64: 0 }; 256],
        ready: Vec::new(),
    }) };
}

pub(super) fn wait(reactor: &Reactor) -> Option<Parked> {
    SCRATCH.with_borrow_mut(|scratch| {
        let Scratch { events, ready } = scratch;
        let fd = reactor.registry.as_raw_fd();
        let delay = timeout(next_timeout());
        // SAFETY: the global registry owns this epoll descriptor. Its
        // registrations store the mio Token in epoll_event.u64. Only
        // this worker can access the initialized event array, and the
        // kernel is given its capacity in elements.
        let count =
            unsafe { libc::epoll_wait(fd, events.as_mut_ptr(), events.len() as i32, delay) };
        let available = scheduler::poll_returned(true);
        reactor.timers.expire(Instant::now(), ready);
        for event in &events[..count.max(0) as usize] {
            let (read, write) = directions(event.events as i32);
            deliver(event.u64 as usize, read, write, ready);
        }
        publish(ready, available)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unbounded_wait_has_no_periodic_timeout() {
        assert_eq!(timeout(None), -1);
    }

    #[test]
    fn a_due_timer_keeps_a_nonblocking_wait() {
        assert_eq!(timeout(Some(Duration::ZERO)), 0);
    }

    #[test]
    fn a_partial_millisecond_rounds_up() {
        assert_eq!(timeout(Some(Duration::from_nanos(1_000_001))), 2);
    }

    #[test]
    fn a_distant_timer_uses_a_representable_interval() {
        assert_eq!(timeout(Some(Duration::MAX)), i32::MAX);
    }

    #[test]
    fn a_peer_fin_only_wakes_readers() {
        assert_eq!(directions(libc::EPOLLRDHUP), (true, false));
    }

    #[test]
    fn an_output_notification_only_wakes_writers() {
        assert_eq!(directions(libc::EPOLLOUT), (false, true));
    }

    #[test]
    fn an_error_releases_both_directions() {
        assert_eq!(directions(libc::EPOLLERR), (true, true));
    }

    #[test]
    fn a_hangup_releases_both_directions() {
        assert_eq!(directions(libc::EPOLLHUP), (true, true));
    }
}
