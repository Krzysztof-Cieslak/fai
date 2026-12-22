//! Shared-count races, exercised on real runtime objects and under Miri.

use std::sync::Barrier;

use super::*;
use crate::tests::lock;

fn message(fields: &[Value]) -> Value {
    // SAFETY: all slots are initialized and transfer one owned word apiece.
    unsafe { fai_make_data(1, fields.len() as i64, fields.as_ptr()) }
}

fn state(value: Value) -> u64 {
    // SAFETY: the caller holds an owner of this boxed value.
    unsafe { rc_load(as_obj(value)) }
}

// A native test thread has no Fai task to park. The sender must have
// filled the channel before this thread can try to receive.
fn receive(channel: Value) -> Value {
    let received = scheduler::fai_recv(channel);
    assert!(is_boxed(received));
    let value = fai_data_field(received, 0);
    fai_drop(received);
    value
}

#[test]
fn channel_moves_a_unique_compact_root_but_shares_nested_graphs() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let channel = fai_mark_shared(scheduler::fai_channel(make_int(1)));
    let receiver = fai_dup(channel);
    let retained = make_str("retained");
    let nested = message(&[fai_dup(retained)]);
    let root = message(&[nested, make_int(9)]);
    let start = Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            start.wait();
            let owned = receive(receiver);
            assert_eq!(state(owned), 1);
            let child = fai_data_field(owned, 0);
            assert_eq!(state(child), MT_FLAG | 2);
            fai_drop(owned);
            let text = fai_data_field(child, 0);
            assert_ne!(state(text) & MT_FLAG, 0);
            fai_drop(child);
            assert_eq!(read_string(text), b"retained");
            fai_drop(text);
        });
        scheduler::fai_send(channel, root);
        start.wait();
        for _ in 0..16 {
            fai_drop(fai_dup(retained));
        }
        fai_drop(retained);
    });
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn a_byte_buffer_moves_between_threads_and_keeps_its_local_count() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let channel = fai_mark_shared(scheduler::fai_channel(make_int(1)));
    let receiver = fai_dup(channel);
    let input = make_bytes(&[0, 255]);
    scheduler::fai_send(channel, input);
    let task = std::thread::spawn(move || {
        let buffer = receive(receiver);
        assert_eq!(state(buffer), 1);
        let output = fai_bytes_concat(buffer, make_bytes(&[1]));
        assert_eq!(output, buffer);
        // SAFETY: the receiver owns the initialized Bytes until the drop below.
        assert_eq!(unsafe { bytes_bytes(output) }, [0, 255, 1]);
        fai_drop(output);
    });
    task.join().unwrap();
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn compact_message_fields_move_independently_of_retained_siblings() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let channel = scheduler::fai_channel(make_int(1));
    let bytes = make_bytes(&[1, 2]);
    let retained = make_str("kept");
    let text = make_str("moved");
    let integer = fai_box_int(i64::MAX);
    let float = fai_box_float((-0.0_f64).to_bits() as i64);
    let root = message(&[bytes, fai_dup(retained), text, integer, float]);
    scheduler::fai_send(fai_dup(channel), root);
    let received = receive(channel);
    assert_eq!(state(received), 1);
    assert_eq!(state(retained), MT_FLAG | 2);
    assert_eq!([state(bytes), state(text), state(integer), state(float)], [1; 4]);
    fai_drop(received);
    assert_eq!(read_string(retained), b"kept");
    fai_drop(retained);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn a_string_view_still_publishes_its_retained_base() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let channel = scheduler::fai_channel(make_int(1));
    let base = make_str(&"a".repeat(128));
    let view = fai_string_take(make_int(64), fai_dup(base));
    assert_eq!(state(base), 2);
    scheduler::fai_send(fai_dup(channel), message(&[view]));
    let received = receive(channel);
    assert_eq!(state(view), MT_FLAG | 1);
    assert_eq!(state(base), MT_FLAG | 2);
    fai_drop(base);
    assert_eq!(read_string(view), [b'a'; 64]);
    fai_drop(received);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn resending_a_buffer_with_a_new_alias_publishes_both_owners() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let channel = scheduler::fai_channel(make_int(1));
    scheduler::fai_send(fai_dup(channel), make_bytes(&[42]));
    let held = receive(fai_dup(channel));
    assert_eq!(state(held), 1);
    scheduler::fai_send(fai_dup(channel), fai_dup(held));
    let again = receive(fai_dup(channel));
    assert_eq!(state(again), MT_FLAG | 2);
    fai_drop(held);
    scheduler::fai_send(fai_dup(channel), message(&[again]));
    let last = receive(channel);
    assert_eq!(state(again), MT_FLAG | 1);
    fai_drop(last);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn a_retained_parent_publishes_a_singly_owned_buffer_too() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let channel = scheduler::fai_channel(make_int(1));
    let bytes = make_bytes(&[255]);
    let root = message(&[bytes]);
    scheduler::fai_send(fai_dup(channel), fai_dup(root));
    let received = receive(channel);
    assert_eq!(state(root), MT_FLAG | 2);
    assert_eq!(state(bytes), MT_FLAG | 1);
    fai_drop(received);
    fai_drop(root);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn a_receiver_cannot_append_into_the_senders_retained_buffer() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let channel = fai_mark_shared(scheduler::fai_channel(make_int(1)));
    let receiver = fai_dup(channel);
    let bytes = make_bytes(&[17, 19]);
    scheduler::fai_send(channel, message(&[fai_dup(bytes)]));
    let task = std::thread::spawn(move || {
        let packet = receive(receiver);
        let field = fai_data_field(packet, 0);
        fai_drop(packet);
        assert_eq!(state(field), MT_FLAG | 2);
        let updated = fai_bytes_concat(field, make_bytes(&[23]));
        assert_ne!(field, updated);
        // SAFETY: the resulting Bytes remains owned until released below.
        assert_eq!(unsafe { bytes_bytes(updated) }, [17, 19, 23]);
        fai_drop(updated);
    });
    // SAFETY: the sender retains a separate owner for the entire exchange.
    assert_eq!(unsafe { bytes_bytes(bytes) }, [17, 19]);
    task.join().unwrap();
    assert_eq!(state(bytes), MT_FLAG | 1);
    fai_drop(bytes);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn a_moved_buffer_becomes_shared_when_the_receiver_publishes_its_message() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let channel = scheduler::fai_channel(make_int(1));
    let bytes = make_bytes(&[0, 128, 255]);
    scheduler::fai_send(fai_dup(channel), message(&[bytes]));
    let received = receive(channel);
    assert_eq!(state(bytes), 1);
    fai_mark_shared(received);
    assert_eq!(state(bytes), MT_FLAG | 1);
    fai_drop(received);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn channel_marks_a_retained_root_and_preserves_the_sender_snapshot() {
    let _guard = lock();
    let before = live_count();
    let channel = scheduler::fai_channel(make_int(1));
    let root = message(&[make_str("old")]);
    scheduler::fai_send(fai_dup(channel), fai_dup(root));
    assert_eq!(state(root), MT_FLAG | 2);
    let other = receive(channel);
    assert_eq!(other, root);
    fai_drop(other);
    assert_eq!(state(root), MT_FLAG | 1);
    let field = fai_data_field(root, 0);
    assert_eq!(state(field), MT_FLAG | 2);
    assert_eq!(read_string(field), b"old");
    fai_drop(field);
    fai_drop(root);
    assert_eq!(live_count(), before);
}

#[test]
fn channel_never_demotes_an_already_shared_sole_owner() {
    let _guard = lock();
    let before = live_count();
    let channel = scheduler::fai_channel(make_int(1));
    scheduler::fai_send(fai_dup(channel), fai_mark_shared(message(&[make_str("old")])));
    let received = receive(channel);
    assert_eq!(state(received), MT_FLAG | 1);
    fai_drop(received);
    assert_eq!(live_count(), before);
}

#[test]
fn moved_compact_message_can_be_republished_with_a_live_alias() {
    let _guard = lock();
    let before = live_count();
    let channel = scheduler::fai_channel(make_int(1));
    scheduler::fai_send(fai_dup(channel), message(&[fai_box_int(i64::MAX)]));
    let received = receive(fai_dup(channel));
    assert_eq!(state(received), 1);
    scheduler::fai_send(fai_dup(channel), fai_dup(received));
    assert_eq!(state(received), MT_FLAG | 2);
    let again = receive(channel);
    fai_drop(received);
    let field = fai_data_field(again, 0);
    assert_eq!(read_int(field), i64::MAX);
    fai_drop(again);
    fai_drop(field);
    assert_eq!(live_count(), before);
}

#[test]
fn moving_a_message_preserves_raw_slots_and_aliased_fields() {
    let _guard = lock();
    let before = live_count();
    let channel = scheduler::fai_channel(make_int(1));
    let text = make_str("twice");
    let fields = [0, text, fai_dup(text)];
    // SAFETY: raw Float zero is in slot zero; the other two slots each own text.
    let root = unsafe { fai_make_data_scalar(intern_data_descriptor(1), 2047, 3, fields.as_ptr()) };
    scheduler::fai_send(fai_dup(channel), root);
    let received = receive(channel);
    assert_eq!(state(received), 1);
    assert_eq!(read_int(fai_data_tag(received)), 2047);
    let raw = fai_data_field(received, 0);
    assert_eq!(read_float(raw).to_bits(), 0);
    fai_drop(raw);
    let alias = fai_data_field(received, 2);
    assert_eq!(state(alias), MT_FLAG | 3);
    fai_drop(received);
    assert_eq!(state(alias), MT_FLAG | 1);
    fai_drop(alias);
    assert_eq!(live_count(), before);
}

#[test]
fn an_extended_message_keeps_the_shared_publication_path() {
    let _guard = lock();
    let before = live_count();
    let channel = scheduler::fai_channel(make_int(1));
    let child = make_str("last");
    let mut fields = [FAI_UNIT; 16];
    fields[15] = child;
    scheduler::fai_send(fai_dup(channel), message(&fields));
    let received = receive(channel);
    assert_eq!(state(received), MT_FLAG | 1);
    assert_eq!(state(child), MT_FLAG | 1);
    fai_drop(received);
    assert_eq!(live_count(), before);
}

#[test]
fn a_closed_channel_discards_the_moved_root_and_its_owned_reference() {
    let _guard = lock();
    let before = live_count();
    let channel = scheduler::fai_channel(make_int(1));
    scheduler::fai_close(fai_dup(channel));
    let child = make_str("still live");
    scheduler::fai_send(channel, message(&[fai_dup(child)]));
    assert_eq!(state(child), MT_FLAG | 1);
    assert_eq!(read_string(child), b"still live");
    fai_drop(child);
    assert_eq!(live_count(), before);
}

#[test]
fn a_channel_releases_a_buffered_move_on_another_thread() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let channel = scheduler::fai_channel(make_int(1));
    scheduler::fai_send(fai_dup(channel), message(&[make_str("pending")]));
    let owned = fai_mark_shared(channel);
    std::thread::spawn(move || fai_drop(owned)).join().unwrap();
    assert_eq!((live_count(), live_bytes()), before);
}

/// Keeps an owning reference on each thread while count changes race with an
/// inspection. The caller's reference survives the joined threads.
fn churn(value: Value, inspect: impl Fn(Value) + Sync) {
    fai_mark_shared(value);
    let start = Barrier::new(3);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            let owned = fai_dup(value);
            let inspect = &inspect;
            let start = &start;
            scope.spawn(move || {
                start.wait();
                for _ in 0..16 {
                    inspect(owned);
                    fai_drop(fai_dup(owned));
                }
                fai_drop(owned);
            });
        }
        start.wait();
        for _ in 0..16 {
            inspect(value);
            fai_drop(fai_dup(value));
        }
    });
}

#[test]
fn shared_count_and_repeated_marking_are_race_free() {
    let _guard = lock();
    let base = live_count();
    let value = fai_box_int(i64::MAX);
    churn(value, |v| {
        fai_mark_shared(v);
    });
    // SAFETY: all worker threads joined; the original reference remains live.
    assert_eq!(unsafe { read_u64(as_obj(value), RC_OFFSET) }, MT_FLAG | 1);
    fai_drop(value);
    assert_eq!(live_count(), base);
}

#[test]
fn shared_record_uniqueness_checks_are_race_free() {
    let _guard = lock();
    let base = live_count();
    let fields = [fai_box_int(i64::MAX)];
    // SAFETY: the field transfers into a one-field data cell.
    let value = unsafe { fai_make_data(0, 1, fields.as_ptr()) };
    churn(value, |v| {
        let updated = fai_record_update(fai_dup(v), imm_int(0), imm_int(42));
        assert_eq!(fai_data_field(updated, 0), imm_int(42));
        fai_drop(updated);
    });
    let field = fai_data_field(value, 0);
    assert_eq!(unbox_int(field), i64::MAX);
    fai_drop(field);
    fai_drop(value);
    assert_eq!(live_count(), base);
}

#[test]
fn shared_array_set_uniqueness_checks_are_race_free() {
    let _guard = lock();
    let base = live_count();
    let value = fai_array_push(fai_array_with_capacity(imm_int(4)), imm_int(7));
    churn(value, |v| {
        let updated = fai_array_set(fai_dup(v), imm_int(0), imm_int(42));
        assert_eq!(fai_array_get(updated, imm_int(0)), imm_int(42));
    });
    assert_eq!(fai_array_get(value, imm_int(0)), imm_int(7));
    assert_eq!(live_count(), base);
}

#[test]
fn shared_array_push_uniqueness_checks_are_race_free() {
    let _guard = lock();
    let base = live_count();
    let value = fai_array_push(fai_array_with_capacity(imm_int(4)), imm_int(7));
    churn(value, |v| {
        let updated = fai_array_push(fai_dup(v), imm_int(42));
        assert_eq!(fai_array_length(updated), imm_int(2));
    });
    assert_eq!(fai_array_length(value), imm_int(1));
    assert_eq!(live_count(), base);
}

#[test]
fn shared_string_uniqueness_checks_are_race_free() {
    let _guard = lock();
    let base = live_count();
    let value = make_string(b"base");
    churn(value, |v| {
        let joined = fai_string_concat(fai_dup(v), make_string(b"!"));
        assert_eq!(read_string(joined), b"base!");
        fai_drop(joined);
    });
    assert_eq!(read_string(value), b"base");
    fai_drop(value);
    assert_eq!(live_count(), base);
}

#[test]
fn shared_cell_can_be_reused_and_published_again() {
    let _guard = lock();
    let base = live_count();
    let fields = [fai_box_int(i64::MAX)];
    // SAFETY: one owned field transfers into the data cell.
    let value = unsafe { fai_make_data(0, 1, fields.as_ptr()) };
    churn(value, |_| {});
    let token = fai_drop_reuse(value);
    assert_eq!(token, value);
    let fields = [fai_box_int(i64::MIN)];
    // SAFETY: the token is exclusively owned and has room for one field.
    let reused = unsafe { fai_reuse(token, 0, 1, fields.as_ptr()) };
    // SAFETY: the reconstructed cell is owned by this thread alone.
    assert_eq!(unsafe { rc_load(as_obj(reused)) }, 1);
    churn(reused, |_| {});
    fai_drop(reused);
    assert_eq!(live_count(), base);
}

#[test]
fn compact_metadata_can_be_read_during_shared_count_churn() {
    let _guard = lock();
    let baseline = live_count();
    let fields = [make_int(11), make_int(22)];
    // SAFETY: the two owned immediate fields initialize one compact data cell.
    let value = unsafe { fai_make_data(123, 2, fields.as_ptr()) };
    churn(value, |v| {
        // SAFETY: churn retains an owning reference while other tasks update counts.
        unsafe {
            assert_eq!(object_kind(as_obj(v)), KIND_DATA);
            assert_eq!(object_size(as_obj(v)), 24);
            assert_eq!(object_data_tag(as_obj(v)), 123);
            assert_eq!(data_len(as_obj(v)), 2);
        }
    });
    fai_drop(value);
    assert_eq!(live_count(), baseline);
}

#[test]
fn immortal_count_is_unchanged_by_concurrent_access() {
    let _guard = lock();
    let value = fai_none_value();
    churn(value, |v| {
        fai_mark_shared(v);
    });
    // SAFETY: the immortal count is constant; every worker has joined.
    assert_eq!(unsafe { read_u64(as_obj(value), RC_OFFSET) }, IMMORTAL_RC);
}
