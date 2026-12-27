//! End-to-end checks of a task that can return its stack between steps.

use std::io::{Read, Write};
use std::sync::Mutex;
use std::time::Duration;

use super::*;
use crate::reactor::tests::{connected_pair, run_driver, wait_for_registrations};
use crate::reactor::{net_handle_value, register};

fn closure(
    code: unsafe extern "C" fn(*const Value, *const Value) -> Value,
    captures: &[Value],
) -> Value {
    // SAFETY: the supplied functions have the uniform single-argument
    // ABI. Each capture transfers to the new closure.
    unsafe {
        crate::fai_make_closure(code as *const u8, 1, captures.len() as u64, captures.as_ptr())
    }
}

unsafe extern "C" fn echo(env: *const Value, args: *const Value) -> Value {
    // SAFETY: the callback receives one owned Bytes and borrows its
    // connection environment. Keep it alive through a direct write.
    let (connection, input) = unsafe { (*env, *args) };
    // SAFETY: input is a live Bytes owned throughout this access.
    let byte = unsafe { crate::bytes_bytes(input) }[0];
    if byte.is_multiple_of(2) {
        let sent = crate::fai_net_send(fai_dup(connection), input);
        let ok = crate::data_tag_of(sent) == 0;
        fai_drop(sent);
        from_bool(ok)
    } else {
        // Give the worker a runnable peer, making a batch possible.
        let _task = scheduler::spawn(Box::new(|| FAI_UNIT));
        let chunks = if byte >= 129 {
            let length = match byte {
                129 => 512,
                131 => 513,
                133 => 2049,
                _ => 2048,
            };
            let body = crate::make_bytes(&vec![byte; length - 1]);
            crate::cons_list(&[input, crate::make_bytes(&[]), body])
        } else {
            crate::cons_list(&[input])
        };
        // SAFETY: the list transfers into the single field of WriteThenRead.
        unsafe { crate::fai_make_data(2, 1, &chunks) }
    }
}

unsafe extern "C" fn init(_env: *const Value, args: *const Value) -> Value {
    // SAFETY: the driver supplies one owned connection.
    closure(echo, &[unsafe { *args }])
}

unsafe extern "C" fn start(env: *const Value, args: *const Value) -> Value {
    // SAFETY: the scope transfers one nursery. The captured connection
    // needs an independent owner for the reader.
    let (nursery, conn) = unsafe { (*args, fai_dup(*env)) };
    fai_net_start_reader(nursery, conn, closure(init, &[]))
}

pub(in crate::reactor) fn exercise(mode: &str) {
    #[cfg(target_os = "linux")]
    if mode == "packed" {
        return packed();
    }
    #[cfg(target_os = "linux")]
    if mode == "pending" {
        return pending();
    }
    #[cfg(target_os = "linux")]
    if mode == "resumed" {
        return resumed();
    }
    let base = (crate::live_count(), crate::live_bytes());
    let (mut stream, mut peer) = connected_pair();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let deferred = matches!(mode, "deferred" | "stacks");
    let handle = scheduler::spawn(Box::new(move || {
        let src = if deferred {
            crate::reactor::IoSource::new(crate::reactor::UNWATCHED)
        } else {
            register(&mut stream).unwrap()
        };
        tx.send(src.clone()).unwrap();
        let conn = net_handle_value(NetObject::Conn { sock: Mutex::new(stream), src });
        scheduler::fai_scope(closure(start, &[conn]))
    }));
    let source = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    wait_for_registrations(&source.read, 1);
    #[cfg(target_os = "linux")]
    if mode == "stacks" {
        // The waiter becomes visible just before the coroutine returns.
        // Wait for the worker to finish handing back its stack.
        while !scheduler::all_workers_waiting() {
            std::thread::yield_now();
        }
        let expected = (!scheduler::has_single_worker()).then_some(1);
        assert_eq!(scheduler::cached_driver_stacks(), expected);
    }
    if deferred {
        assert_eq!(
            source.watched.load(std::sync::atomic::Ordering::Relaxed),
            crate::reactor::WATCH_READ
        );
    }
    if mode != "cancel-initial" {
        for n in 0..32 {
            let mut bytes = [0; 11];
            peer.write_all(&[n; 11]).unwrap();
            peer.read_exact(&mut bytes).unwrap();
            assert_eq!(bytes, [n; 11]);
            wait_for_registrations(&source.read, 1);
        }
    }
    if mode == "close" {
        peer.shutdown(std::net::Shutdown::Write).unwrap();
    } else {
        scheduler::cancel_handle(&handle);
    }
    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    let status = scheduler::block_on(Box::new(move || scheduler::await_handle(&handle)));
    assert_eq!(status, FAI_UNIT);
    #[cfg(target_os = "linux")]
    if mode == "stacks" {
        let expected = (!scheduler::has_single_worker()).then_some(0);
        assert_eq!(scheduler::cached_driver_stacks(), expected);
    }
    assert_eq!(source.read.lock().unwrap().waiters.len(), 0);
    assert!(!crate::reactor::reactor().sources.lock().unwrap().contains_key(&source.token));
    assert_eq!((crate::live_count(), crate::live_bytes()), base);
}

#[cfg(target_os = "linux")]
#[test]
fn a_single_worker_keeps_the_shared_stack_pool() {
    run_driver("read-driver:stacks", 1);
}

#[cfg(target_os = "linux")]
#[test]
fn quiescence_reclaims_the_worker_stacks_after_reader_cancellation() {
    run_driver("read-driver:stacks", 4);
}

#[cfg(target_os = "linux")]
fn packed() {
    let base = (crate::live_count(), crate::live_bytes());
    let mut peers = Vec::new();
    let mut sockets = Vec::new();
    // Make the whole batch readable before starting any handlers. Mixing
    // complete and oversized replies also checks the direct fallback.
    for n in 0..96_u8 {
        let (mut stream, mut peer) = connected_pair();
        let marker = 129 + (n % 64) * 2;
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        peer.write_all(&[marker]).unwrap();
        peer.shutdown(std::net::Shutdown::Write).unwrap();
        let src = register(&mut stream).unwrap();
        sockets.push(NetObject::Conn { sock: Mutex::new(stream), src });
        peers.push((peer, marker));
    }
    let result = scheduler::block_on(Box::new(move || {
        let workers: Vec<_> = sockets
            .into_iter()
            .map(|socket| {
                scheduler::spawn(Box::new(move || {
                    scheduler::fai_scope(closure(start, &[net_handle_value(socket)]))
                }))
            })
            .collect();
        for worker in workers {
            assert_eq!(scheduler::await_handle(&worker), FAI_UNIT);
        }
        FAI_UNIT
    }));
    assert_eq!(result, FAI_UNIT);
    for (mut peer, byte) in peers {
        let mut data = Vec::new();
        peer.read_to_end(&mut data).unwrap();
        let length = match byte {
            129 => 512,
            131 => 513,
            133 => 2049,
            _ => 2048,
        };
        assert_eq!(data, vec![byte; length]);
    }
    assert_eq!((crate::live_count(), crate::live_bytes()), base);
}

#[cfg(target_os = "linux")]
#[test]
fn a_busy_reader_batch_can_fill_the_byte_buffer_several_times() {
    run_driver("read-driver:packed", 1);
}

#[cfg(target_os = "linux")]
#[test]
fn a_reader_can_resume_on_another_worker_after_a_byte_limit_flush() {
    run_driver("read-driver:packed", 4);
}

#[cfg(target_os = "linux")]
#[test]
fn a_suspended_handler_finishes_the_reply_and_reads_eof_on_its_stack() {
    run_driver("read-driver:resumed", 1);
}

#[cfg(target_os = "linux")]
fn resumed() {
    unsafe extern "C" fn after_wait(env: *const Value, args: *const Value) -> Value {
        // A sole worker must switch tasks before this await can finish.
        let child = scheduler::spawn(Box::new(|| FAI_UNIT));
        assert_eq!(scheduler::await_handle(&child), FAI_UNIT);
        // SAFETY: pass the unchanged environment and owned input to echo.
        unsafe { echo(env, args) }
    }
    let base = (crate::live_count(), crate::live_bytes());
    let (mut stream, mut peer) = connected_pair();
    peer.write_all(&[129]).unwrap();
    peer.shutdown(std::net::Shutdown::Write).unwrap();
    scheduler::block_on(Box::new(move || {
        let src = register(&mut stream).unwrap();
        let conn = net_handle_value(NetObject::Conn { sock: Mutex::new(stream), src });
        let mut reader = Reader {
            conn,
            callback: closure(after_wait, &[fai_dup(conn)]),
            fresh: false,
            waiting: false,
            pending: None,
        };
        assert!(reader.step().is_ready());
        assert!(reader.pending.is_none());
        FAI_UNIT
    }));
    let mut wire = Vec::new();
    peer.read_to_end(&mut wire).unwrap();
    assert_eq!(wire, vec![129; 512]);
    assert_eq!((crate::live_count(), crate::live_bytes()), base);
}

#[cfg(target_os = "linux")]
fn pending() {
    let base = (crate::live_count(), crate::live_bytes());
    let (mut stream, mut peer) = connected_pair();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let result = scheduler::block_on(Box::new(move || {
        let src = register(&mut stream).unwrap();
        let conn = net_handle_value(NetObject::Conn { sock: Mutex::new(stream), src });
        let chunks = crate::cons_list(&[crate::make_bytes(b"payload")]);
        let mut reader = Reader {
            conn,
            callback: FAI_UNIT,
            fresh: false,
            waiting: false,
            pending: Some((chunks, 7)),
        };
        // A previous packet has completed. Entering the new wait must
        // invalidate that result before an unrelated wake can observe it.
        let completion = scheduler::current_parked().complete_send(7);
        scheduler::begin_send();
        assert!(reader.step().is_pending());
        assert_eq!(reader.pending, Some((chunks, 7)));
        let _published = completion.complete_send(-libc::EPIPE);
        assert!(reader.step().is_ready());
        assert!(reader.pending.is_none());
        FAI_UNIT
    }));
    assert_eq!(result, FAI_UNIT);
    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    assert_eq!((crate::live_count(), crate::live_bytes()), base);
}

#[cfg(target_os = "linux")]
#[test]
fn an_unrelated_wake_cannot_release_or_repeat_a_queued_response() {
    run_driver("read-driver:pending", 1);
}

#[test]
fn eof_joins_the_same_reader_after_repeated_idle_periods() {
    run_driver("read-driver:close", 1);
}

#[cfg(target_os = "linux")]
#[test]
fn a_deferred_reader_registers_before_returning_its_stack() {
    run_driver("read-driver:deferred", 4);
}

#[test]
fn cancellation_wakes_an_idle_connection_before_the_first_request() {
    run_driver("read-driver:cancel-initial", 4);
}

#[test]
fn cancellation_after_processing_retracts_the_read_waiter() {
    run_driver("read-driver:cancel-later", 4);
}

#[test]
fn a_different_writer_requires_ordinary_dispatch() {
    let _guard = crate::tests::lock();
    let before = crate::live_count();
    let method = closure(init, &[]);
    let other = closure(init, &[]);
    let selected = fai_net_driver_available(
        fai_dup(method),
        fai_dup(method),
        fai_dup(method),
        fai_dup(method),
        fai_dup(method),
        fai_dup(method),
        method,
        other,
    );
    assert_eq!(selected, from_bool(false));
    assert_eq!(crate::live_count(), before);
}
