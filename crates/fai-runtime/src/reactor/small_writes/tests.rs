//! Checks for bounded TCP probes, including hosts where ring setup is disabled.

use std::io::{IoSlice, Read, Write};
use std::sync::Mutex;

use super::*;
use crate::reactor::{
    self,
    tests::{connected_pair, run_driver},
};

#[test]
fn a_reply_hint_is_valid_for_one_send() {
    received(32);
    assert!(reply(32));
    assert!(!reply(32));
}

#[test]
fn a_write_to_a_different_socket_retires_the_hint() {
    received(32);
    assert!(!reply(33));
    assert!(!reply(32));
}

#[test]
fn a_new_task_turn_cannot_inherit_a_reply_hint() {
    run_driver("batch-send:expire", 1);
}

#[test]
fn an_immediate_reader_can_return_its_stack_for_a_full_packet() {
    received(17);
    let packet = [b'x'; LIMIT];
    assert_eq!(plan_reply(17, &[IoSlice::new(&packet)]), Some(Reply::ReturnStack(LIMIT)));
    assert!(!reply(17));
}

#[test]
fn a_resumed_reader_keeps_its_stack_at_the_ordinary_send_limit() {
    received(17);
    reset();
    let body = [b'x'; SEND_LIMIT - 1];
    let chunks = [IoSlice::new(b"a"), IoSlice::new(b""), IoSlice::new(&body)];
    assert_eq!(plan_reply(17, &chunks), Some(Reply::KeepStack(SEND_LIMIT)));
    assert!(!reply(17));
}

#[test]
fn an_oversized_resumed_reply_goes_directly_to_the_socket() {
    reset();
    let packet = [b'x'; SEND_LIMIT + 1];
    assert_eq!(plan_reply(17, &[IoSlice::new(&packet)]), None);
}

#[test]
fn a_different_socket_cannot_authorize_returning_the_stack() {
    received(18);
    assert_eq!(plan_reply(17, &[IoSlice::new(b"abc")]), Some(Reply::KeepStack(3)));
    assert!(!reply(18));
}

#[test]
fn an_empty_resumed_response_never_parks_for_a_write() {
    reset();
    assert_eq!(plan_reply(17, &[IoSlice::new(b"")]), None);
}

#[test]
fn empty_buffers_need_no_slot() {
    assert_eq!(packet_size(&[IoSlice::new(b"")], LIMIT), None);
}

#[test]
fn a_ninth_chunk_stays_on_the_direct_path() {
    let chunks = [IoSlice::new(b"x"); MAX_CHUNKS + 1];
    assert_eq!(packet_size(&chunks[..MAX_CHUNKS], LIMIT), Some(MAX_CHUNKS));
    assert_eq!(packet_size(&chunks, LIMIT), None);
}

#[test]
fn ordinary_writes_still_fit_the_original_slot() {
    let body = [b'x'; 511];
    let chunks = [IoSlice::new(b"a"), IoSlice::new(&body)];
    assert_eq!(packet_size(&chunks, SEND_LIMIT), Some(512));
}

#[test]
fn only_a_completed_reader_can_queue_a_larger_message() {
    let body = [b'x'; 512];
    let chunks = [IoSlice::new(b"a"), IoSlice::new(&body)];
    assert_eq!(packet_size(&chunks, SEND_LIMIT), None);
    assert_eq!(packet_size(&chunks, LIMIT), Some(513));
}

#[test]
fn a_split_message_can_fill_the_last_byte() {
    let mut slot = [1; LIMIT];
    let data = [0x81; LIMIT - 2];
    let bytes = [IoSlice::new(&data), IoSlice::new(&[]), IoSlice::new(b"\0x")];
    assert_eq!(packet_size(&bytes, LIMIT), Some(2048));
    gather(&mut slot, &bytes);
    assert_eq!(&slot[..LIMIT - 2], &data);
    assert_eq!(&slot[LIMIT - 2..], b"\0x");
}

#[test]
fn never_queue_a_prefix_of_an_oversized_message() {
    let data = [17; LIMIT];
    let bytes = [IoSlice::new(&data), IoSlice::new(b"!")];
    assert_eq!(packet_size(&bytes, LIMIT), None);
}

#[test]
fn a_short_header_with_a_large_body_needs_no_ring() {
    let body = [1; LIMIT * 8];
    assert_eq!(packet_size(&[IoSlice::new(b"head"), IoSlice::new(&body)], LIMIT), None);
}

#[test]
fn a_group_can_run_out_of_packets_with_storage_remaining() {
    assert!(room(BATCH - 1, BATCH - 1, 1));
    assert!(!room(BATCH, BATCH, 1));
}

#[test]
fn the_byte_limit_can_finish_a_group_before_the_last_slot() {
    assert!(room(15, LIMIT * 15, LIMIT));
    assert!(!room(16, LIMIT * 15 + 1, LIMIT));
    assert!(!room(16, STORAGE, 1));
}

#[test]
fn adjacent_packets_of_different_widths_do_not_overlap() {
    let mut storage = vec![0; STORAGE];
    let large = vec![0x94; LIMIT - 1];
    let first = [IoSlice::new(b"abc")];
    let next = [IoSlice::new(b"d"), IoSlice::new(&large)];
    let final_part = [IoSlice::new(b"ef"), IoSlice::new(&[]), IoSlice::new(b"g")];
    gather(&mut storage[..3], &first);
    gather(&mut storage[3..3 + LIMIT], &next);
    gather(&mut storage[3 + LIMIT..6 + LIMIT], &final_part);
    assert_eq!(&storage[..4], b"abcd");
    assert_eq!(&storage[4..3 + LIMIT], large.as_slice());
    assert_eq!(&storage[3 + LIMIT..7 + LIMIT], b"efg\0");
}

mod proptests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn every_packet_fits_in_one_group_without_overwriting_earlier_messages(
            lengths in prop::collection::vec(0usize..=LIMIT + 1, 1..=2 * BATCH),
            split in 0usize..=LIMIT,
        ) {
            let mut storage = vec![0; STORAGE];
            let mut expected = Vec::new();
            let mut count = 0;
            for (i, length) in lengths.into_iter().enumerate() {
                let data = vec![i as u8; length];
                let (head, tail) = data.split_at(split.min(length));
                let chunks = [IoSlice::new(head), IoSlice::new(b""), IoSlice::new(tail)];
                if length == 0 || length > LIMIT {
                    prop_assert_eq!(packet_size(&chunks, LIMIT), None);
                    continue;
                }
                prop_assert_eq!(packet_size(&chunks, LIMIT), Some(length));
                prop_assert_eq!(packet_size(&chunks, SEND_LIMIT), (length <= 512).then_some(length));
                if !room(count, expected.len(), length) {
                    prop_assert!(count == BATCH || expected.len() + length > STORAGE);
                    prop_assert_eq!(&storage[..expected.len()], expected.as_slice());
                    count = 0;
                    expected.clear();
                }
                prop_assert!(room(count, expected.len(), length));
                let at = expected.len();
                gather(&mut storage[at..at + length], &chunks);
                expected.extend_from_slice(&data);
                count += 1;
            }
            prop_assert_eq!(&storage[..expected.len()], expected.as_slice());
        }
    }
}

#[test]
fn successful_progress_survives_cancellation() {
    assert_eq!(outcome(7, true).unwrap().unwrap(), 7);
}

#[test]
fn a_closed_connection_does_not_retry() {
    assert_eq!(
        outcome(-libc::EPIPE, false).unwrap().unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
}

#[test]
fn a_full_socket_returns_to_the_readiness_probe() {
    assert!(outcome(-libc::EAGAIN, false).is_none());
}

#[test]
fn a_cancelled_sender_does_not_begin_another_probe() {
    let error = outcome(-libc::EAGAIN, true).unwrap().unwrap_err();
    assert_eq!(error.to_string(), scheduler::CANCELLED_MESSAGE);
}

#[test]
fn an_unsubmitted_slot_returns_to_the_ordinary_path() {
    assert!(outcome(RETRY, false).is_none());
}

#[test]
fn a_refused_opcode_leaves_the_socket_usable() {
    assert!(unavailable(-libc::EPERM));
    assert!(outcome(-libc::EPERM, false).is_none());
}

#[test]
fn an_unsupported_operation_disables_future_batches() {
    assert!(unavailable(-libc::EOPNOTSUPP));
    assert!(outcome(-libc::EOPNOTSUPP, false).is_none());
}

#[test]
fn transient_backpressure_does_not_disable_batching() {
    assert!(!unavailable(-libc::EAGAIN));
    assert!(!unavailable(-libc::EINTR));
}

#[test]
fn cancellation_prevents_replaying_a_denied_request() {
    let error = outcome(-libc::EACCES, true).unwrap().unwrap_err();
    assert_eq!(error.to_string(), scheduler::CANCELLED_MESSAGE);
}

#[test]
fn a_failed_submission_still_waits_for_every_consumed_entry() {
    let mut turns = 0;
    let reusable = finish(6, |submit| {
        turns += 1;
        match turns {
            1 => {
                assert!(submit);
                (1, None)
            }
            2 => {
                assert!(submit);
                (1, Some(2))
            }
            3 | 4 => {
                assert!(!submit);
                (1, None)
            }
            _ => panic!("waited for an unsubmitted request"),
        }
    });
    assert_eq!(turns, 4);
    assert!(!reusable);
}

#[test]
fn a_denied_enter_releases_all_unsubmitted_requests() {
    let mut calls = 0;
    assert!(!finish(BATCH, |submit| {
        assert!(submit);
        calls += 1;
        (0, Some(BATCH))
    }));
    assert_eq!(calls, 1);
}

#[test]
fn interruption_can_leave_both_completions_and_an_unsubmitted_suffix() {
    let mut turns = 0;
    let reusable = finish(3, |submit| {
        assert!(submit);
        turns += 1;
        match turns {
            1 => (0, None),
            2 => (1, None),
            3 => (2, None),
            _ => panic!("unexpected submission"),
        }
    });
    assert!(reusable);
    assert_eq!(turns, 3);
}

#[test]
fn an_unrelated_wake_cannot_confirm_a_send() {
    run_driver("batch-send:wake", 1);
}

#[test]
fn cancellation_waits_for_the_actual_send_result() {
    run_driver("batch-send:cancel", 1);
}

#[test]
fn a_busy_worker_delivers_each_message_to_its_own_peer() {
    run_driver("batch-send:single", 1);
}

#[test]
fn completed_sends_survive_task_migration() {
    run_driver("batch-send:pool", 4);
}

#[test]
fn a_disabled_ring_retains_the_normal_send_path() {
    run_driver("batch-send:disabled", 1);
}

#[test]
fn continuous_input_flushes_a_previous_tasks_pending_packet() {
    run_driver("batch-send:continuous", 1);
}

fn continuous_input() {
    let (mut stream, mut peer) = connected_pair();
    let result = scheduler::block_on(Box::new(move || {
        let src = reactor::register(&mut stream).unwrap();
        let connection = Arc::new(NetObject::Conn { sock: Mutex::new(stream), src });
        let (tx, rx) = std::sync::mpsc::channel();
        let sender = scheduler::spawn(Box::new(move || {
            let NetObject::Conn { sock, src } = &*connection else { unreachable!() };
            received(src.token);
            reactor::send_loop(&connection, sock, src, b"sent").unwrap();
            tx.send(()).unwrap();
            crate::FAI_UNIT
        }));
        // The returning task is runnable when the sender queues its packet.
        scheduler::note_tcp_write(1);
        scheduler::before_tcp_read(1);
        for _ in 0..64 {
            scheduler::before_tcp_read(1);
        }
        let completed = rx.try_recv().is_ok();
        scheduler::await_handle(&sender);
        crate::from_bool(completed)
    }));
    assert_eq!(result, crate::from_bool(true));
    let mut wire = Vec::new();
    peer.read_to_end(&mut wire).unwrap();
    assert_eq!(wire, b"sent");
}

#[test]
fn a_full_peer_window_can_park_and_cancel_a_sender() {
    run_driver("batch-send:pressure", 1);
}

fn expire() {
    let answer = scheduler::block_on(Box::new(|| {
        received(77);
        let next = scheduler::spawn(Box::new(|| crate::from_bool(!reply(77))));
        let expired = scheduler::await_handle(&next);
        crate::from_bool(expired == crate::from_bool(true) && !reply(77))
    }));
    assert_eq!(answer, crate::from_bool(true));
}

// Fill the socket without holding up the scheduler. A full nonblocking
// send must return to the ordinary readiness registration, where the
// controlling thread can cancel it without ever opening the peer window.
fn pressure() {
    let (mut stream, mut peer) = connected_pair();
    let src = reactor::register(&mut stream).unwrap();
    let chunk = [77; 32768];
    loop {
        match stream.write(&chunk) {
            Ok(0) => panic!("closed loopback"),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => panic!("loopback write: {e}"),
        }
    }
    let watch = Arc::clone(&src);
    let socket = Arc::new(NetObject::Conn { sock: Mutex::new(stream), src });
    let sender = scheduler::spawn(Box::new(move || {
        let NetObject::Conn { sock, src } = &*socket else { unreachable!() };
        loop {
            let marker = scheduler::spawn(Box::new(|| crate::FAI_UNIT));
            received(src.token);
            let result = reactor::send_loop(&socket, sock, src, &[77; SEND_LIMIT]);
            scheduler::await_handle(&marker);
            if let Err(error) = result {
                return crate::from_bool(error == scheduler::CANCELLED_MESSAGE);
            }
        }
    }));
    reactor::tests::wait_for_registrations(&watch.write, 1);
    scheduler::cancel_handle(&sender);
    let result = scheduler::block_on(Box::new(move || scheduler::await_handle(&sender)));
    assert_eq!(result, crate::from_bool(true));
    assert_eq!(watch.write.lock().unwrap().waiters.len(), 0);
    let mut wire = Vec::new();
    peer.read_to_end(&mut wire).unwrap();
    assert!(!wire.is_empty() && wire.iter().all(|&b| b == 77));
}

// The sole worker must have suspended the sender before it can run the
// publisher. Both cancellation and spurious wakes precede the real result.
fn early_wake(cancel: bool) {
    let (tx, rx) = std::sync::mpsc::channel();
    let sender = scheduler::spawn(Box::new(move || {
        tx.send((scheduler::current_parked(), scheduler::current_parked())).unwrap();
        let count = scheduler::finish_send();
        crate::from_bool(count == 241 && scheduler::is_cancelled() == cancel)
    }));
    let (wake, completion) = rx.recv().unwrap();
    if cancel {
        scheduler::cancel_handle(&sender);
    } else {
        scheduler::unpark(wake);
    }
    let publisher = scheduler::spawn(Box::new(move || {
        scheduler::unpark(completion.complete_send(241));
        crate::FAI_UNIT
    }));
    let answer = scheduler::block_on(Box::new(move || {
        scheduler::await_handle(&publisher);
        scheduler::await_handle(&sender)
    }));
    assert_eq!(answer, crate::from_bool(true));
}

fn exchange(disabled: bool) {
    let baseline = (crate::live_count(), crate::live_bytes());
    let mut peers = Vec::new();
    let mut sockets = Vec::new();
    for i in 0..3 * BATCH {
        let (mut socket, mut peer) = connected_pair();
        let source = reactor::register(&mut socket).unwrap();
        peer.write_all(b"ab").unwrap();
        let payload = vec![i as u8; SEND_LIMIT - 2];
        let expected = [&payload[..], b"\0!", &payload[..], &payload[..]].concat();
        peers.push((peer, expected));
        sockets.push((socket, source, payload));
    }
    let status = scheduler::block_on(Box::new(move || {
        if disabled {
            STATE.with_borrow_mut(|state| *state = State::Disabled);
        }
        let tasks: Vec<_> = sockets
            .into_iter()
            .map(|(sock, src, data)| {
                scheduler::spawn(Box::new(move || {
                    let connection =
                        reactor::net_handle_value(NetObject::Conn { sock: Mutex::new(sock), src });
                    let receive = || {
                        let result =
                            reactor::fai_net_recv(crate::fai_dup(connection), crate::imm_int(1));
                        assert_eq!(crate::fai_data_tag(result), crate::imm_int(0));
                        crate::fai_drop(result);
                    };
                    receive();
                    let first =
                        crate::cons_list(&[crate::make_bytes(&data), crate::make_bytes(b"\0!")]);
                    let one = reactor::fai_net_send_many(crate::fai_dup(connection), first);
                    receive();
                    let two =
                        reactor::fai_net_send(crate::fai_dup(connection), crate::make_bytes(&data));
                    let three = reactor::fai_net_send(connection, crate::make_bytes(&data));
                    let ok = one == reactor::permanent_success() && two == one && three == one;
                    crate::fai_drop(one);
                    crate::fai_drop(two);
                    crate::fai_drop(three);
                    crate::from_bool(ok)
                }))
            })
            .collect();
        crate::from_bool(
            tasks.iter().all(|task| scheduler::await_handle(task) == crate::from_bool(true)),
        )
    }));
    assert_eq!(status, crate::from_bool(true));
    for (mut peer, expected) in peers {
        let mut wire = Vec::new();
        peer.read_to_end(&mut wire).unwrap();
        assert_eq!(wire, expected);
    }
    assert_eq!((crate::live_count(), crate::live_bytes()), baseline);
}

pub(in crate::reactor) fn exercise(mode: &str) {
    match mode {
        "continuous" => continuous_input(),
        "expire" => expire(),
        "pressure" => pressure(),
        "wake" | "cancel" => early_wake(mode == "cancel"),
        "disabled" | "single" | "pool" => exchange(mode == "disabled"),
        _ => panic!("unknown send test mode"),
    }
}
