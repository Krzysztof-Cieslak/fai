//! Linux accepted connections can start without poll interest.
//! Use a bounded child process for checks that exercise real waits.

use super::tests::{connected_pair, run_driver, wait_for_registrations};
use super::*;
use std::io::Read;

fn published(src: &IoSource) -> bool {
    reactor().sources.lock().unwrap().contains_key(&src.token)
}

#[test]
fn accepting_and_writing_immediately_needs_no_registration() {
    let mut listener = TcpListener::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let address = listener.local_addr().unwrap();
    let registered = register(&mut listener).unwrap();
    let mut listener = Mutex::new(listener);
    let mut peer = std::net::TcpStream::connect(address).unwrap();
    let connection = accept_loop(&listener, &registered).unwrap();
    let NetObject::Conn { sock, src } = &connection else { unreachable!() };
    let source = Arc::clone(src);
    assert_eq!(source.watched.load(Ordering::Relaxed), UNWATCHED);
    assert_eq!(try_write(sock, src, |s| s.write(b"x")).unwrap(), 1);
    let mut byte = [0];
    peer.read_exact(&mut byte).unwrap();
    assert_eq!(&byte, b"x");
    assert!(!published(src));
    drop(connection);
    assert!(!published(&source));
    deregister(&registered, listener.get_mut().unwrap());
}

#[test]
fn a_terminal_error_never_installs_a_watch() {
    let (stream, _peer) = connected_pair();
    let source = IoSource::new(UNWATCHED);
    let failure =
        try_write(&Mutex::new(stream), &source, |_| Err(io::ErrorKind::ConnectionReset.into()));
    assert_eq!(failure.unwrap_err().kind(), io::ErrorKind::ConnectionReset);
    assert!(!published(&source));
    assert_eq!(source.write.lock().unwrap().waiters.len(), 0);
}

#[test]
fn a_failed_registration_retracts_only_its_own_token_and_does_not_park() {
    let (mut stream, _peer) = connected_pair();
    let initial = register(&mut stream).unwrap();
    let source = IoSource::new(UNWATCHED);
    let mut socket = Mutex::new(stream);
    let failure = try_write(&socket, &source, |_| Err(io::ErrorKind::WouldBlock.into()));
    assert_eq!(failure.unwrap_err().kind(), io::ErrorKind::Other);
    assert!(published(&initial));
    assert!(!published(&source));
    assert_eq!(source.watched.load(Ordering::Relaxed), UNWATCHED);
    assert_eq!(source.write.lock().unwrap().waiters.len(), 0);
    deregister(&initial, socket.get_mut().unwrap());
}

#[test]
fn the_reactor_thread_delivers_input_already_present_on_subscription() {
    run_driver("subscription:arrive", 1);
}

#[test]
fn an_already_writable_socket_wakes_the_first_blocked_sender() {
    run_driver("subscription:writable", 4);
}

#[test]
fn adding_write_interest_preserves_a_pending_read() {
    run_driver("subscription:both", 4);
}

#[test]
fn simultaneous_readers_share_one_readable_subscription() {
    run_driver("subscription:readers", 4);
}

#[test]
fn cancelling_a_wait_keeps_the_socket_available_to_a_later_reader() {
    run_driver("subscription:cancel", 4);
}

#[test]
fn close_wakes_the_first_waiter_on_a_newly_subscribed_connection() {
    run_driver("subscription:close", 1);
}

#[test]
fn input_arriving_before_the_first_subscription_wakes_a_sole_worker() {
    run_driver("subscription:worker:arrive", 1);
}

#[test]
fn the_worker_pool_observes_bytes_queued_before_subscription() {
    run_driver("subscription:worker:arrive", 4);
}

#[test]
fn a_writable_subscription_can_wake_an_idle_worker() {
    run_driver("subscription:worker:writable", 4);
}

#[test]
fn a_worker_adding_write_interest_preserves_another_workers_read() {
    run_driver("subscription:worker:both", 4);
}

#[test]
fn concurrent_pollers_wake_both_readers_from_one_edge() {
    run_driver("subscription:worker:readers", 4);
}

#[test]
fn the_worker_pool_can_reuse_a_subscription_after_cancellation() {
    run_driver("subscription:worker:cancel", 4);
}

#[test]
fn closing_a_subscribed_stream_wakes_a_reader_in_the_worker_pool() {
    run_driver("subscription:worker:close", 4);
}

#[test]
fn a_cancelled_cached_receive_leaves_the_other_reader_subscribed() {
    run_driver("subscription:worker:window", 4);
}

fn cached_readers(connection: &Arc<NetObject>, peer: &mut std::net::TcpStream) {
    let baseline = (crate::live_count(), crate::live_bytes());
    let NetObject::Conn { src, .. } = &**connection else { unreachable!() };
    let first = Arc::clone(connection);
    let (tx, rx) = std::sync::mpsc::channel();
    let cancelled = scheduler::spawn(Box::new(move || {
        let NetObject::Conn { sock, src } = &*first else { unreachable!() };
        let err = recv_value(sock, src, crate::receive_cache::CAPACITY).unwrap_err();
        assert_eq!(err, scheduler::CANCELLED_MESSAGE);
        tx.send(()).unwrap();
        crate::FAI_UNIT
    }));
    wait_for_registrations(&src.read, 1);
    let second = Arc::clone(connection);
    let incoming = scheduler::spawn(Box::new(move || {
        let NetObject::Conn { sock, src } = &*second else { unreachable!() };
        recv_value(sock, src, crate::receive_cache::CAPACITY).unwrap()
    }));
    wait_for_registrations(&src.read, 2);
    assert_eq!(src.watched.load(Ordering::Relaxed), WATCH_READ);
    assert_eq!((crate::live_count(), crate::live_bytes()), baseline);
    scheduler::cancel_handle(&cancelled);
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(src.read.lock().unwrap().waiters.len(), 1);
    assert!(published(src));
    peer.write_all(b"x").unwrap();
    scheduler::block_on(Box::new(move || {
        assert_eq!(scheduler::await_handle(&cancelled), crate::FAI_UNIT);
        let bytes = scheduler::await_handle(&incoming);
        // SAFETY: the completed task returned one owned Bytes reference.
        assert_eq!(unsafe { crate::bytes_bytes(bytes) }, b"x");
        crate::fai_drop(bytes);
        crate::FAI_UNIT
    }));
    assert_eq!((crate::live_count(), crate::live_bytes()), baseline);
}

fn reader(connection: &Arc<NetObject>) -> Arc<scheduler::Handle> {
    let socket = Arc::clone(connection);
    scheduler::spawn(Box::new(move || {
        let NetObject::Conn { sock, src } = &*socket else { unreachable!() };
        let result = recv_loop(sock, src, 1);
        match result {
            Ok(bytes) if bytes.is_empty() => crate::imm_int(0),
            Ok(bytes) => crate::imm_int(i64::from(bytes[0])),
            Err(error) if error == scheduler::CANCELLED_MESSAGE => crate::imm_int(-1),
            Err(error) => panic!("{error}"),
        }
    }))
}

pub(super) fn exercise(mode: &str) {
    // Creating an IoSource also chooses the poll driver. Install it inside
    // the task when the worker should drive readiness, before making a token.
    let mode = if let Some(mode) = mode.strip_prefix("worker:") {
        scheduler::block_on(Box::new(|| {
            assert!(reactor().worker_poll.is_some());
            crate::FAI_UNIT
        }));
        assert_eq!(shared_waits(), !scheduler::has_single_worker());
        mode
    } else {
        assert!(reactor().worker_poll.is_none());
        mode
    };
    let (stream, mut peer) = connected_pair();
    let src = IoSource::new(UNWATCHED);
    let connection = Arc::new(NetObject::Conn { sock: Mutex::new(stream), src: src.clone() });
    let NetObject::Conn { sock, .. } = &*connection else { unreachable!() };
    let task = Arc::clone(&connection);
    if mode == "window" {
        cached_readers(&task, &mut peer);
        drop(task);
    } else if mode == "arrive" || mode == "writable" {
        let write = mode == "writable";
        scheduler::block_on(Box::new(move || {
            let NetObject::Conn { sock, src } = &*task else { unreachable!() };
            let result = if write {
                try_write(sock, src, |_| Err(io::ErrorKind::WouldBlock.into()))
            } else {
                try_io(&src.read, || {
                    tcp_probe(sock, src, WATCH_READ, |_| {
                        peer.write_all(b"x").unwrap();
                        Err(io::ErrorKind::WouldBlock.into())
                    })
                })
            };
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
            assert!(published(src));
            if write {
                assert_eq!(src.watched.load(Ordering::Relaxed), WATCH_BOTH);
                assert_eq!(src.write.lock().unwrap().waiters.len(), 0);
            } else {
                assert_eq!(src.watched.load(Ordering::Relaxed), WATCH_READ);
                assert_eq!(recv_loop(sock, src, 1).unwrap(), b"x");
            }
            crate::FAI_UNIT
        }));
    } else {
        let first = reader(&task);
        wait_for_registrations(&src.read, 1);
        assert_eq!(src.watched.load(Ordering::Relaxed), WATCH_READ);
        assert!(published(&src));
        match mode {
            "both" => {
                let writer = scheduler::spawn(Box::new(move || {
                    let NetObject::Conn { sock, src } = &*task else { unreachable!() };
                    let res = try_write(sock, src, |_| Err(io::ErrorKind::WouldBlock.into()));
                    assert_eq!(res.unwrap_err().kind(), io::ErrorKind::WouldBlock);
                    assert_eq!(try_write(sock, src, |s| s.write(b"w")).unwrap(), 1);
                    crate::FAI_UNIT
                }));
                let mut response = [0];
                peer.read_exact(&mut response).unwrap();
                assert_eq!(&response, b"w");
                peer.write_all(b"r").unwrap();
                let value = scheduler::block_on(Box::new(move || {
                    scheduler::await_handle(&writer);
                    scheduler::await_handle(&first)
                }));
                assert_eq!(value, crate::imm_int(i64::from(b'r')));
                assert_eq!(src.watched.load(Ordering::Relaxed), WATCH_BOTH);
            }
            "readers" => {
                let second = reader(&task);
                wait_for_registrations(&src.read, 2);
                peer.write_all(b"ab").unwrap();
                scheduler::block_on(Box::new(move || {
                    let a = scheduler::await_handle(&first);
                    let b = scheduler::await_handle(&second);
                    assert_eq!(a + b, crate::imm_int(97) + crate::imm_int(98));
                    crate::FAI_UNIT
                }));
                assert_eq!(src.watched.load(Ordering::Relaxed), WATCH_READ);
                drop(task);
            }
            "cancel" => {
                scheduler::cancel_handle(&first);
                let cancelled =
                    scheduler::block_on(Box::new(move || scheduler::await_handle(&first)));
                assert_eq!(cancelled, crate::imm_int(-1));
                assert_eq!(src.read.lock().unwrap().waiters.len(), 0);
                let next = reader(&task);
                wait_for_registrations(&src.read, 1);
                peer.shutdown(Shutdown::Write).unwrap();
                let eof = scheduler::block_on(Box::new(move || scheduler::await_handle(&next)));
                assert_eq!(eof, crate::imm_int(0));
                drop(task);
            }
            "close" => {
                close_connection(sock, &src);
                let end = scheduler::block_on(Box::new(move || scheduler::await_handle(&first)));
                assert_eq!(end, crate::imm_int(0));
                drop(task);
            }
            _ => panic!("unknown subscription case"),
        }
    }
    assert_eq!(src.read.lock().unwrap().waiters.len(), 0);
    assert_eq!(src.write.lock().unwrap().waiters.len(), 0);
    drop(connection);
    assert!(!published(&src));
}
