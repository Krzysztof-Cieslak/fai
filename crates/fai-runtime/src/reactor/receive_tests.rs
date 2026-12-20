//! Final ownership, storage limits, and byte semantics for TCP receive buffers.

use super::ReceiveBuffer;
use crate::receive_cache::CAPACITY;
use crate::{
    STRING_BYTES_OFFSET, allocation_stats, as_obj, bytes_bytes, fai_bytes_to_string, fai_drop,
    fai_dup, fai_hash_borrowed, fai_mark_shared, live_bytes, live_count, make_bytes, rc_load,
    values_equal,
};

const SIZE: i64 = (CAPACITY + STRING_BYTES_OFFSET) as i64;

fn system() -> i64 {
    allocation_stats::current().system_bytes
}

/// Use a fresh cache and verify the worker releases every backing allocation.
#[track_caller]
fn isolated(check: impl FnOnce() + Send + 'static) {
    let _guard = crate::tests::lock();
    let before = (live_count(), live_bytes(), system());
    std::thread::spawn(check).join().unwrap();
    assert_eq!((live_count(), live_bytes(), system()), before);
}

#[test]
fn exhausted_reads_reuse_bounded_storage_and_restore_live_counters() {
    isolated(|| {
        let baseline = (live_count(), live_bytes());
        let initial = system();
        for _ in 0..16 {
            let buffers: Vec<_> = (0..80).map(|_| ReceiveBuffer::new(CAPACITY)).collect();
            assert_eq!(system() - initial, 80 * SIZE);
            assert_eq!(live_count() - baseline.0, 80);
            assert_eq!(live_bytes() - baseline.1, 80 * SIZE);
            drop(buffers);
            assert_eq!(system() - initial, 64 * SIZE);
            assert_eq!((live_count(), live_bytes()), baseline);
        }
    });
}

#[test]
fn a_new_receive_cannot_observe_the_previous_payload() {
    isolated(|| {
        let original = ReceiveBuffer::new(CAPACITY).filled(CAPACITY, 0xff);
        fai_drop(original);
        let next = ReceiveBuffer::new(CAPACITY);
        assert_eq!(next.value, original);
        // SAFETY: the length is initialized on acquisition, before the read.
        assert!(unsafe { bytes_bytes(next.value) }.is_empty());
        let short = next.filled(1, 7);
        assert_ne!(short, original);
        // SAFETY: the returned Bytes owns its single initialized byte.
        assert_eq!(unsafe { bytes_bytes(short) }, [7]);
        fai_drop(short);
    });
}

#[test]
fn a_reused_buffer_transfers_only_the_initialized_utf8_prefix() {
    isolated(|| {
        let old = ReceiveBuffer::new(CAPACITY).filled(CAPACITY, 0xff);
        fai_drop(old);
        let bytes = ReceiveBuffer::new(CAPACITY).filled(CAPACITY / 4, b'a');
        assert_eq!(bytes, old);
        assert_eq!(crate::fai_bytes_is_utf8_borrowed(bytes), crate::from_bool(true));
        let text = fai_bytes_to_string(bytes);
        assert_eq!(text, bytes);
        assert_eq!(crate::read_string(text), vec![b'a'; CAPACITY / 4]);
        fai_drop(text);
    });
}

#[test]
fn an_empty_read_of_recycled_storage_has_no_payload() {
    isolated(|| {
        let old = ReceiveBuffer::new(CAPACITY).filled(CAPACITY, 0x80);
        fai_drop(old);
        let buffer = ReceiveBuffer::new(CAPACITY);
        assert_eq!(buffer.value, old);
        let empty = buffer.filled(0, 0);
        // SAFETY: the returned Bytes owns its initialized, empty prefix.
        assert!(unsafe { bytes_bytes(empty) }.is_empty());
        fai_drop(empty);
    });
}

#[test]
fn a_shared_alias_keeps_its_buffer_until_the_last_drop() {
    isolated(|| {
        let owner = fai_mark_shared(ReceiveBuffer::new(CAPACITY).filled(CAPACITY, 0xab));
        let alias = fai_dup(owner);
        fai_drop(owner);
        let next = ReceiveBuffer::new(CAPACITY);
        assert_ne!(next.value, alias);
        // SAFETY: the alias is still live and holds the full initialized payload.
        assert!(unsafe { bytes_bytes(alias) }.iter().all(|b| *b == 0xab));
        fai_drop(alias);
        let reused = ReceiveBuffer::new(CAPACITY);
        assert_eq!(reused.value, owner);
        // SAFETY: the new buffer owns a live allocation with a fresh count word.
        assert_eq!(unsafe { rc_load(as_obj(reused.value)) }, 1);
    });
}

#[test]
fn final_drop_on_another_thread_recycles_on_that_thread() {
    isolated(|| {
        let original = std::thread::spawn(|| {
            fai_mark_shared(ReceiveBuffer::new(CAPACITY).filled(CAPACITY, 0))
        })
        .join()
        .unwrap();
        fai_drop(original);
        let next = ReceiveBuffer::new(CAPACITY);
        assert_eq!(next.value, original);
    });
}

#[test]
fn equal_ordinary_bytes_hash_identically_and_do_not_enter_the_cache() {
    isolated(|| {
        let received = ReceiveBuffer::new(CAPACITY).filled(CAPACITY, 0);
        let before = system();
        let ordinary = make_bytes(&vec![0; CAPACITY]);
        assert!(values_equal(received, ordinary));
        assert_eq!(fai_hash_borrowed(received), fai_hash_borrowed(ordinary));
        fai_drop(ordinary);
        assert_eq!(system(), before);
        fai_drop(received);
    });
}

#[test]
fn transferred_strings_retain_ordinary_reclamation() {
    isolated(|| {
        let before = system();
        let value = ReceiveBuffer::new(CAPACITY).filled(CAPACITY, 0);
        let text = fai_bytes_to_string(value);
        assert_eq!(value, text);
        fai_drop(text);
        assert_eq!(system(), before);
    });
}

#[test]
fn a_smaller_read_with_the_same_aligned_size_is_not_cached() {
    isolated(|| {
        let before = system();
        drop(ReceiveBuffer::new(CAPACITY - 1));
        assert_eq!(system(), before);
    });
}

#[test]
fn larger_receive_buffers_still_release_immediately() {
    isolated(|| {
        let before = system();
        drop(ReceiveBuffer::new(CAPACITY + 1));
        assert_eq!(system(), before);
        let mapped = allocation_stats::current().mapped_bytes;
        drop(ReceiveBuffer::new(64 * 1024));
        assert_eq!(allocation_stats::current().mapped_bytes, mapped);
    });
}

#[test]
fn a_quarter_full_read_keeps_its_storage_through_a_list() {
    isolated(|| {
        let buffer = ReceiveBuffer::new(CAPACITY);
        let original = buffer.value;
        let bytes = buffer.filled(CAPACITY / 4, 0);
        assert_eq!(original, bytes);
        let list = crate::cons_list(&[bytes]);
        fai_drop(list);
        assert_eq!(ReceiveBuffer::new(CAPACITY).value, original);
    });
}

mod proptests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn repeated_receives_expose_only_their_own_prefix(
            reads in prop::collection::vec((0usize..=CAPACITY, any::<u8>(), any::<bool>()), 1..16)
        ) {
            isolated(move || {
                for (n, fill, shared) in reads {
                    let value = ReceiveBuffer::new(CAPACITY).filled(n, fill);
                    if shared {
                        fai_mark_shared(value);
                    }
                    // SAFETY: finish publishes a live Bytes buffer with exactly n initialized bytes.
                    let bytes = unsafe { bytes_bytes(value) };
                    assert_eq!(bytes.len(), n);
                    assert!(bytes.iter().all(|v| *v == fill));
                    fai_drop(value);
                }
            });
        }
    }
}
