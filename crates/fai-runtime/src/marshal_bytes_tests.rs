//! `Bytes` marshalling for user `foreign` calls.
use super::*;
use crate::tests::lock;

#[test]
fn empty_bytes_marshals_with_a_zero_length() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let input = make_bytes(&[]);
    reset_allocations();
    let ptr = fai_marshal_bytes_ptr(input);
    let len = fai_marshal_bytes_len(input);
    assert_eq!(allocations(), 0);
    assert_eq!(len, 0);
    assert_ne!(ptr, 0);
    // SAFETY: `ptr` is non-null and the length is zero.
    let empty = unsafe { std::slice::from_raw_parts(ptr as *const u8, 0) };
    assert!(empty.is_empty());
    fai_drop(input);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn binary_bytes_marshal_pointer_and_length() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let input = make_bytes(&[0x00, 0xFF, 0xFE, 0x80, 0x41]);
    reset_allocations();
    let ptr = fai_marshal_bytes_ptr(input);
    let len = fai_marshal_bytes_len(input);
    assert_eq!(allocations(), 0);
    assert_eq!(len, 5);
    // SAFETY: `input` owns a live buffer of `len` bytes at `ptr`.
    let seen = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
    assert_eq!(seen, [0x00, 0xFF, 0xFE, 0x80, 0x41]);
    fai_drop(input);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn result_copies_binary_bytes() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let input = make_bytes(&[0x00, 0xFF, 0xFE, 0x80]);
    let ptr = fai_marshal_bytes_ptr(input);
    let len = fai_marshal_bytes_len(input);
    // SAFETY: `ptr` and `len` describe the live input buffer.
    let result = unsafe { fai_marshal_bytes_result(ptr, len) };
    assert_ne!(result, input);
    fai_drop(input);
    // SAFETY: `result` owns an independent copy of the bytes.
    assert_eq!(unsafe { bytes_bytes(result) }, [0x00, 0xFF, 0xFE, 0x80]);
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn result_copies_a_subrange_at_a_nonzero_offset() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let input = make_bytes(&[10, 20, 30, 40, 50]);
    let start = fai_marshal_bytes_ptr(input) + 2;
    // SAFETY: `start` points to the third byte of the live input and two bytes follow.
    let result = unsafe { fai_marshal_bytes_result(start, 3) };
    assert_ne!(result, input);
    // SAFETY: `result` owns an independent copy of the selected bytes.
    assert_eq!(unsafe { bytes_bytes(result) }, [30, 40, 50]);
    fai_drop(result);
    fai_drop(input);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn result_with_a_null_pointer_is_empty() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    reset_allocations();
    // SAFETY: a null pointer selects the empty result before reading memory.
    let result = unsafe { fai_marshal_bytes_result(0, 4) };
    assert_eq!(allocations(), 0);
    assert_eq!(result, make_bytes(&[]));
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn result_with_zero_length_is_empty() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let input = make_bytes(&[1, 2, 3]);
    let ptr = fai_marshal_bytes_ptr(input);
    reset_allocations();
    // SAFETY: `ptr` is valid and zero length requests no bytes.
    let result = unsafe { fai_marshal_bytes_result(ptr, 0) };
    assert_eq!(allocations(), 0);
    assert_eq!(result, make_bytes(&[]));
    fai_drop(result);
    fai_drop(input);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn result_with_negative_length_is_empty() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let input = make_bytes(&[1, 2, 3]);
    let ptr = fai_marshal_bytes_ptr(input);
    reset_allocations();
    // SAFETY: a negative length selects the empty result before reading memory.
    let result = unsafe { fai_marshal_bytes_result(ptr, -1) };
    assert_eq!(allocations(), 0);
    assert_eq!(result, make_bytes(&[]));
    fai_drop(result);
    fai_drop(input);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn result_copies_native_owned_buffer_independently() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let mut native: Vec<u8> = vec![0xDE, 0xAD, 0x00, 0xFF, 0x80];
    // SAFETY: `native` stays live through the copy.
    let result = unsafe { fai_marshal_bytes_result(native.as_ptr() as i64, native.len() as i64) };
    native.fill(0);
    drop(native);
    // SAFETY: `result` owns its own copy independent of the native buffer.
    assert_eq!(unsafe { bytes_bytes(result) }, [0xDE, 0xAD, 0x00, 0xFF, 0x80]);
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn shared_large_page_mapped_bytes_round_trip_without_input_allocations() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    // Exceed the 16 KiB independent page-mapping threshold.
    let payload: Vec<u8> = (0..24_576).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
    let input = fai_mark_shared(make_bytes(&payload));
    reset_allocations();
    let ptr = fai_marshal_bytes_ptr(input);
    let len = fai_marshal_bytes_len(input);
    assert_eq!(allocations(), 0);
    assert_eq!(len, payload.len() as i64);
    // SAFETY: `ptr` and `len` refer to the live shared buffer.
    let copy = unsafe { fai_marshal_bytes_result(ptr, len) };
    assert_eq!(allocations(), 1);
    assert_ne!(copy, input);
    fai_drop(input);
    // SAFETY: `copy` owns an independent large buffer after `input` is dropped.
    assert_eq!(unsafe { bytes_bytes(copy) }, payload.as_slice());
    fai_drop(copy);
    assert_eq!((live_count(), live_bytes()), baseline);
}
