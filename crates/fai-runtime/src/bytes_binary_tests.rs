//! Binary `Bytes` builders and numeric readers preserve byte order, widths,
//! reservations and value semantics.
use super::*;
use crate::tests::lock;

#[test]
fn with_capacity_zero_returns_shared_empty() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let empty = fai_bytes_with_capacity_raw(0);
    assert_eq!(empty, make_bytes(&[]));
    // SAFETY: the result is the immortal shared empty buffer.
    unsafe { assert_eq!(rc_load(as_obj(empty)), IMMORTAL_RC) };
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn with_capacity_negative_returns_shared_empty() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    assert_eq!(fai_bytes_with_capacity_raw(-1), make_bytes(&[]));
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn with_capacity_minimum_returns_shared_empty() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    assert_eq!(fai_bytes_with_capacity_raw(i64::MIN), make_bytes(&[]));
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn with_capacity_starts_at_zero_length() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = fai_bytes_with_capacity_raw(16);
    // SAFETY: `buffer` owns a fresh inline Bytes allocation.
    unsafe {
        assert!(bytes_bytes(buffer).is_empty());
        assert_eq!(string_cap(buffer), 16);
    }
    fai_drop(buffer);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn with_capacity_retains_reservation_through_first_push() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = fai_bytes_with_capacity_raw(16);
    reset_allocations();
    let pushed = fai_bytes_push_u32_le_raw(buffer, 0x11223344);
    assert_eq!(pushed, buffer);
    assert_eq!(allocations(), 0);
    // SAFETY: the returned buffer owns its appended bytes.
    assert_eq!(unsafe { bytes_bytes(pushed) }, [0x44, 0x33, 0x22, 0x11]);
    fai_drop(pushed);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn with_capacity_retains_reservation_through_first_concat() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = fai_bytes_with_capacity_raw(8);
    let suffix = make_bytes(&[0xAA, 0xBB]);
    reset_allocations();
    let joined = fai_bytes_concat(buffer, suffix);
    assert_eq!(joined, buffer);
    assert_eq!(allocations(), 0);
    // SAFETY: the joined buffer owns the concatenated prefix and suffix.
    assert_eq!(unsafe { bytes_bytes(joined) }, [0xAA, 0xBB]);
    fai_drop(joined);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn preallocated_loop_appends_every_width_without_allocating() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let text = make_str("abc");
    let mut buffer = fai_bytes_with_capacity_raw(1024);
    reset_allocations();
    for i in 0..16 {
        buffer = fai_bytes_push_byte_raw(buffer, i);
        buffer = fai_bytes_push_u16_le_raw(buffer, i * 0x0102);
        buffer = fai_bytes_push_u16_be_raw(buffer, i * 0x0102);
        buffer = fai_bytes_push_u32_le_raw(buffer, i * 0x01020304);
        buffer = fai_bytes_push_u32_be_raw(buffer, i * 0x01020304);
        buffer = fai_bytes_push_i64_le_raw(buffer, i * 0x0102030405060708);
        buffer = fai_bytes_push_i64_be_raw(buffer, i * 0x0102030405060708);
        buffer = fai_bytes_push_f32_le_raw(buffer, i as f64 + 0.5);
        buffer = fai_bytes_push_f32_be_raw(buffer, i as f64 + 0.5);
        buffer = fai_bytes_push_f64_le_raw(buffer, i as f64 + 0.25);
        buffer = fai_bytes_push_f64_be_raw(buffer, i as f64 + 0.25);
        buffer = fai_bytes_push_string_borrowed(buffer, text);
    }
    assert_eq!(allocations(), 0);
    // SAFETY: the loop kept one initialized inline buffer.
    let bytes = unsafe { bytes_bytes(buffer) };
    assert_eq!(bytes.len(), 16 * 56);
    assert_eq!(bytes[0], 0);
    assert_eq!(&bytes[53..56], b"abc");
    assert_eq!(bytes[15 * 56], 15);
    assert_eq!(&bytes[15 * 56 + 53..15 * 56 + 56], b"abc");
    fai_drop(buffer);
    fai_drop(text);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn growth_moves_contents_into_a_doubled_buffer() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = fai_bytes_with_capacity_raw(8);
    reset_allocations();
    let full = fai_bytes_push_u32_le_raw(buffer, 0x11223344);
    let full = fai_bytes_push_u32_le_raw(full, 0x55667788);
    assert_eq!(full, buffer);
    assert_eq!(allocations(), 0);
    let grown = fai_bytes_push_byte_raw(full, 0x99);
    assert_ne!(grown, full);
    assert_eq!(allocations(), 1);
    // SAFETY: `grown` owns an inline buffer with the copied prefix.
    unsafe {
        assert_eq!(string_cap(grown), 16);
        assert_eq!(bytes_bytes(grown), [0x44, 0x33, 0x22, 0x11, 0x88, 0x77, 0x66, 0x55, 0x99]);
    }
    fai_drop(grown);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn shared_snapshot_stays_unchanged_when_appending() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = fai_bytes_with_capacity_raw(8);
    let first = fai_bytes_push_u32_le_raw(buffer, 0x11223344);
    let snapshot = fai_dup(first);
    reset_allocations();
    let changed = fai_bytes_push_u32_le_raw(first, 0x55667788);
    assert_ne!(changed, snapshot);
    assert_eq!(allocations(), 1);
    // SAFETY: both values own independent inline buffers.
    unsafe {
        assert_eq!(bytes_bytes(snapshot), [0x44, 0x33, 0x22, 0x11]);
        assert_eq!(bytes_bytes(changed), [0x44, 0x33, 0x22, 0x11, 0x88, 0x77, 0x66, 0x55]);
    }
    fai_drop(snapshot);
    fai_drop(changed);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn last_atomic_owner_keeps_appending_in_place() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let shared = fai_mark_shared(fai_bytes_with_capacity_raw(8));
    reset_allocations();
    let appended = fai_bytes_push_u32_le_raw(shared, 0x11223344);
    assert_eq!(appended, shared);
    assert_eq!(allocations(), 0);
    // SAFETY: the buffer remains the sole shared owner after the in-place append.
    unsafe { assert_eq!(rc_load(as_obj(appended)), MT_FLAG | 1) };
    let second = fai_bytes_push_u16_be_raw(appended, 0xABCD);
    assert_eq!(second, shared);
    assert_eq!(allocations(), 0);
    // SAFETY: both appends stayed inside the reservation.
    unsafe { assert_eq!(bytes_bytes(second), [0x44, 0x33, 0x22, 0x11, 0xAB, 0xCD]) };
    fai_drop(second);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn u16_bytes_follow_the_requested_endianness() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = fai_bytes_push_u16_le_raw(make_bytes(&[]), 0x1234);
    let buffer = fai_bytes_push_u16_be_raw(buffer, 0x1234);
    // SAFETY: the buffer owns both appended values.
    assert_eq!(unsafe { bytes_bytes(buffer) }, [0x34, 0x12, 0x12, 0x34]);
    fai_drop(buffer);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn u32_bytes_follow_the_requested_endianness() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = fai_bytes_push_u32_le_raw(make_bytes(&[]), 0x12345678);
    let buffer = fai_bytes_push_u32_be_raw(buffer, 0x12345678);
    // SAFETY: the buffer owns both appended values.
    assert_eq!(unsafe { bytes_bytes(buffer) }, [0x78, 0x56, 0x34, 0x12, 0x12, 0x34, 0x56, 0x78]);
    fai_drop(buffer);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn i64_bytes_follow_the_requested_endianness() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = fai_bytes_push_i64_le_raw(make_bytes(&[]), 0x0102030405060708);
    let buffer = fai_bytes_push_i64_be_raw(buffer, 0x0102030405060708);
    // SAFETY: the buffer owns both appended values.
    assert_eq!(unsafe { bytes_bytes(buffer) }, [8, 7, 6, 5, 4, 3, 2, 1, 1, 2, 3, 4, 5, 6, 7, 8]);
    fai_drop(buffer);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn f32_bytes_follow_the_requested_endianness() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = fai_bytes_push_f32_le_raw(make_bytes(&[]), 1.5);
    let buffer = fai_bytes_push_f32_be_raw(buffer, 1.5);
    // SAFETY: the buffer owns both appended IEEE-754 encodings.
    assert_eq!(unsafe { bytes_bytes(buffer) }, [0x00, 0x00, 0xC0, 0x3F, 0x3F, 0xC0, 0x00, 0x00]);
    fai_drop(buffer);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn f64_bytes_follow_the_requested_endianness() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = fai_bytes_push_f64_le_raw(make_bytes(&[]), 1.5);
    let buffer = fai_bytes_push_f64_be_raw(buffer, 1.5);
    // SAFETY: the buffer owns both appended IEEE-754 encodings.
    assert_eq!(
        unsafe { bytes_bytes(buffer) },
        [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xF8, 0x3F, 0x3F, 0xF8, 0, 0, 0, 0, 0, 0]
    );
    fai_drop(buffer);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn push_byte_keeps_the_low_eight_bits() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = make_bytes(&[]);
    let buffer = fai_bytes_push_byte_raw(buffer, 0x1FF);
    let buffer = fai_bytes_push_byte_raw(buffer, -1);
    let buffer = fai_bytes_push_byte_raw(buffer, -256);
    let buffer = fai_bytes_push_byte_raw(buffer, 0x100);
    let buffer = fai_bytes_push_byte_raw(buffer, 255);
    // SAFETY: the buffer owns every appended byte.
    assert_eq!(unsafe { bytes_bytes(buffer) }, [0xFF, 0xFF, 0x00, 0x00, 0xFF]);
    fai_drop(buffer);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn push_u16_keeps_the_low_sixteen_bits() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = fai_bytes_push_u16_le_raw(make_bytes(&[]), 0x12345);
    let buffer = fai_bytes_push_u16_be_raw(buffer, 0x12345);
    let buffer = fai_bytes_push_u16_le_raw(buffer, -1);
    let buffer = fai_bytes_push_u16_be_raw(buffer, -2);
    let buffer = fai_bytes_push_u16_le_raw(buffer, 0x1_0000);
    // SAFETY: the buffer owns every appended value.
    assert_eq!(
        unsafe { bytes_bytes(buffer) },
        [0x45, 0x23, 0x23, 0x45, 0xFF, 0xFF, 0xFF, 0xFE, 0x00, 0x00]
    );
    fai_drop(buffer);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn push_u32_keeps_the_low_thirty_two_bits() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = fai_bytes_push_u32_le_raw(make_bytes(&[]), 0x1_2345_6789);
    let buffer = fai_bytes_push_u32_be_raw(buffer, 0x1_2345_6789);
    let buffer = fai_bytes_push_u32_le_raw(buffer, -1);
    let buffer = fai_bytes_push_u32_be_raw(buffer, -2);
    // SAFETY: the buffer owns every appended value.
    assert_eq!(
        unsafe { bytes_bytes(buffer) },
        [
            0x89, 0x67, 0x45, 0x23, 0x23, 0x45, 0x67, 0x89, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
            0xFF, 0xFE
        ]
    );
    fai_drop(buffer);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn push_i64_records_the_signed_extremes() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let low = fai_bytes_push_i64_le_raw(make_bytes(&[]), i64::MIN);
    let low = fai_bytes_push_i64_be_raw(low, i64::MIN);
    let high = fai_bytes_push_i64_le_raw(make_bytes(&[]), i64::MAX);
    let high = fai_bytes_push_i64_be_raw(high, i64::MAX);
    let minus = fai_bytes_push_i64_le_raw(make_bytes(&[]), -1);
    let minus = fai_bytes_push_i64_be_raw(minus, -1);
    // SAFETY: each buffer owns its appended values.
    unsafe {
        assert_eq!(bytes_bytes(low), [0, 0, 0, 0, 0, 0, 0, 0x80, 0x80, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            bytes_bytes(high),
            [
                0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F, 0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
                0xFF, 0xFF
            ]
        );
        assert_eq!(bytes_bytes(minus), [0xFF; 16]);
    }
    fai_drop(low);
    fai_drop(high);
    fai_drop(minus);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn i64_reads_return_signed_values() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let low = fai_bytes_push_i64_le_raw(make_bytes(&[]), i64::MIN);
    let low = fai_bytes_push_i64_be_raw(low, i64::MIN);
    let high = fai_bytes_push_i64_le_raw(make_bytes(&[]), i64::MAX);
    let high = fai_bytes_push_i64_be_raw(high, i64::MAX);
    let minus = fai_bytes_push_i64_le_raw(make_bytes(&[]), -1);
    assert_eq!(fai_bytes_read_i64_le_raw_borrowed(low, 0), i64::MIN);
    assert_eq!(fai_bytes_read_i64_be_raw_borrowed(low, 8), i64::MIN);
    assert_eq!(fai_bytes_read_i64_le_raw_borrowed(high, 0), i64::MAX);
    assert_eq!(fai_bytes_read_i64_be_raw_borrowed(high, 8), i64::MAX);
    assert_eq!(fai_bytes_read_i64_le_raw_borrowed(minus, 0), -1);
    fai_drop(low);
    fai_drop(high);
    fai_drop(minus);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn u16_reads_are_zero_extended() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let ones = make_bytes(&[0xFF, 0xFF]);
    let swapped = make_bytes(&[0x34, 0x12]);
    assert_eq!(fai_bytes_read_u16_le_raw_borrowed(ones, 0), 0xFFFF);
    assert_eq!(fai_bytes_read_u16_be_raw_borrowed(ones, 0), 0xFFFF);
    assert_eq!(fai_bytes_read_u16_le_raw_borrowed(swapped, 0), 0x1234);
    assert_eq!(fai_bytes_read_u16_be_raw_borrowed(swapped, 0), 0x3412);
    fai_drop(ones);
    fai_drop(swapped);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn u32_reads_are_zero_extended() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let ones = make_bytes(&[0xFF, 0xFF, 0xFF, 0xFF]);
    let swapped = make_bytes(&[0x78, 0x56, 0x34, 0x12]);
    assert_eq!(fai_bytes_read_u32_le_raw_borrowed(ones, 0), 0xFFFF_FFFF);
    assert_eq!(fai_bytes_read_u32_be_raw_borrowed(ones, 0), 0xFFFF_FFFF);
    assert_eq!(fai_bytes_read_u32_le_raw_borrowed(swapped, 0), 0x1234_5678);
    assert_eq!(fai_bytes_read_u32_be_raw_borrowed(swapped, 0), 0x7856_3412);
    fai_drop(ones);
    fai_drop(swapped);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn f32_conversion_rounds_to_nearest_even() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let tie = 1.0 + 2f64.powi(-24);
    let tie_up = 1.0 + 3.0 * 2f64.powi(-24);
    let even = fai_bytes_push_f32_le_raw(make_bytes(&[]), tie);
    let away = fai_bytes_push_f32_le_raw(make_bytes(&[]), tie_up);
    // SAFETY: both buffers hold one binary32 encoding.
    unsafe {
        assert_eq!(bytes_bytes(even), 1.0f32.to_le_bytes());
        assert_eq!(bytes_bytes(away), 0x3F80_0002u32.to_le_bytes());
        assert_eq!(fai_bytes_read_f32_le_raw_borrowed(even, 0), 1.0);
        assert_eq!(
            fai_bytes_read_f32_le_raw_borrowed(away, 0),
            f64::from(f32::from_bits(0x3F80_0002))
        );
    }
    fai_drop(even);
    fai_drop(away);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn f32_preserves_signed_zero() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let negative = fai_bytes_push_f32_le_raw(make_bytes(&[]), -0.0);
    let positive = fai_bytes_push_f32_be_raw(make_bytes(&[]), 0.0);
    // SAFETY: both buffers hold one binary32 encoding.
    unsafe {
        assert_eq!(bytes_bytes(negative), (-0.0f32).to_le_bytes());
        assert_eq!(bytes_bytes(positive), 0.0f32.to_be_bytes());
        let read = fai_bytes_read_f32_le_raw_borrowed(negative, 0);
        assert_eq!(read.to_bits(), (-0.0f64).to_bits());
        assert_eq!(fai_bytes_read_f32_be_raw_borrowed(positive, 0).to_bits(), 0.0f64.to_bits());
    }
    fai_drop(negative);
    fai_drop(positive);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn f32_preserves_infinities() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let positive = fai_bytes_push_f32_le_raw(make_bytes(&[]), f64::INFINITY);
    let negative = fai_bytes_push_f32_be_raw(make_bytes(&[]), f64::NEG_INFINITY);
    // SAFETY: both buffers hold one binary32 encoding.
    unsafe {
        assert_eq!(bytes_bytes(positive), f32::INFINITY.to_le_bytes());
        assert_eq!(bytes_bytes(negative), f32::NEG_INFINITY.to_be_bytes());
        assert_eq!(fai_bytes_read_f32_le_raw_borrowed(positive, 0), f64::INFINITY);
        assert_eq!(fai_bytes_read_f32_be_raw_borrowed(negative, 0), f64::NEG_INFINITY);
    }
    fai_drop(positive);
    fai_drop(negative);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn f32_nan_stays_nan() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let noise = f64::from_bits(0x7FF8_0000_0000_0001);
    let buffer = fai_bytes_push_f32_be_raw(make_bytes(&[]), noise);
    // SAFETY: the buffer holds one binary32 encoding.
    unsafe {
        assert_eq!(bytes_bytes(buffer), (noise as f32).to_be_bytes());
        assert!(fai_bytes_read_f32_be_raw_borrowed(buffer, 0).is_nan());
    }
    fai_drop(buffer);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn f64_preserves_nan_payload_bits() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let value = f64::from_bits(0x7FF8_0000_0000_1234);
    let little = fai_bytes_push_f64_le_raw(make_bytes(&[]), value);
    let big = fai_bytes_push_f64_be_raw(make_bytes(&[]), value);
    // SAFETY: both buffers hold one binary64 encoding.
    unsafe {
        assert_eq!(bytes_bytes(little), value.to_bits().to_le_bytes());
        assert_eq!(bytes_bytes(big), value.to_bits().to_be_bytes());
        assert_eq!(fai_bytes_read_f64_le_raw_borrowed(little, 0).to_bits(), value.to_bits());
        assert_eq!(fai_bytes_read_f64_be_raw_borrowed(big, 0).to_bits(), value.to_bits());
    }
    fai_drop(little);
    fai_drop(big);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn f64_preserves_signed_zero_bits() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = fai_bytes_push_f64_le_raw(make_bytes(&[]), -0.0);
    // SAFETY: the buffer holds one binary64 encoding.
    unsafe {
        assert_eq!(bytes_bytes(buffer), (-0.0f64).to_bits().to_le_bytes());
        assert_eq!(fai_bytes_read_f64_le_raw_borrowed(buffer, 0).to_bits(), (-0.0f64).to_bits());
    }
    fai_drop(buffer);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn push_string_appends_inline_ascii() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let prefix = make_bytes(&[0x7F]);
    let text = make_str("AB");
    let buffer = fai_bytes_push_string_borrowed(prefix, text);
    // SAFETY: `text` is borrowed for the whole call and the buffer owns its bytes.
    assert_eq!(unsafe { bytes_bytes(buffer) }, [0x7F, 65, 66]);
    fai_drop(buffer);
    fai_drop(text);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn push_string_appends_utf8_bytes() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let text = make_str("éλ");
    let buffer = fai_bytes_push_string_borrowed(make_bytes(&[]), text);
    // SAFETY: `text` is borrowed for the whole call.
    assert_eq!(unsafe { bytes_bytes(buffer) }, "éλ".as_bytes());
    fai_drop(buffer);
    fai_drop(text);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn push_string_appends_a_substring_view() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let source = "abcdefghij".repeat(8);
    let expected = source.as_bytes()[5..45].to_vec();
    let text = fai_string_substring(make_int(5), make_int(40), make_str(&source));
    // SAFETY: the view either borrows its base or owns an independent copy.
    assert!(unsafe { is_string_slice(text) });
    let buffer = fai_bytes_push_string_borrowed(fai_bytes_with_capacity_raw(64), text);
    // SAFETY: `text` stays live across the append.
    assert_eq!(unsafe { bytes_bytes(buffer) }, expected.as_slice());
    fai_drop(buffer);
    fai_drop(text);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn push_string_of_empty_text_keeps_reservation() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buffer = fai_bytes_with_capacity_raw(8);
    let empty = make_str("");
    reset_allocations();
    let same = fai_bytes_push_string_borrowed(buffer, empty);
    assert_eq!(same, buffer);
    assert_eq!(allocations(), 0);
    let pushed = fai_bytes_push_u32_le_raw(same, 0x11223344);
    assert_eq!(pushed, buffer);
    assert_eq!(allocations(), 0);
    // SAFETY: the reservation carried over the empty append.
    assert_eq!(unsafe { bytes_bytes(pushed) }, [0x44, 0x33, 0x22, 0x11]);
    fai_drop(pushed);
    fai_drop(empty);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn unaligned_reads_match_the_aligned_encoding() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let data = [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19];
    let input = make_bytes(&data);
    reset_allocations();
    assert_eq!(
        fai_bytes_read_u16_le_raw_borrowed(input, 1),
        i64::from(u16::from_le_bytes([data[1], data[2]]))
    );
    assert_eq!(
        fai_bytes_read_u16_be_raw_borrowed(input, 1),
        i64::from(u16::from_be_bytes([data[1], data[2]]))
    );
    assert_eq!(
        fai_bytes_read_u32_le_raw_borrowed(input, 3),
        i64::from(u32::from_le_bytes([data[3], data[4], data[5], data[6]]))
    );
    assert_eq!(
        fai_bytes_read_u32_be_raw_borrowed(input, 3),
        i64::from(u32::from_be_bytes([data[3], data[4], data[5], data[6]]))
    );
    assert_eq!(
        fai_bytes_read_i64_le_raw_borrowed(input, 5),
        i64::from_le_bytes([
            data[5], data[6], data[7], data[8], data[9], data[10], data[11], data[12]
        ])
    );
    assert_eq!(
        fai_bytes_read_i64_be_raw_borrowed(input, 5),
        i64::from_be_bytes([
            data[5], data[6], data[7], data[8], data[9], data[10], data[11], data[12]
        ])
    );
    let f32_le = fai_bytes_read_f32_le_raw_borrowed(input, 3);
    let f32_be = fai_bytes_read_f32_be_raw_borrowed(input, 3);
    assert_eq!(f32_le, f64::from(f32::from_le_bytes([data[3], data[4], data[5], data[6]])));
    assert_eq!(f32_be, f64::from(f32::from_be_bytes([data[3], data[4], data[5], data[6]])));
    let f64_le = fai_bytes_read_f64_le_raw_borrowed(input, 5);
    let f64_be = fai_bytes_read_f64_be_raw_borrowed(input, 5);
    assert_eq!(
        f64_le.to_bits(),
        u64::from_le_bytes([
            data[5], data[6], data[7], data[8], data[9], data[10], data[11], data[12]
        ])
    );
    assert_eq!(
        f64_be.to_bits(),
        u64::from_be_bytes([
            data[5], data[6], data[7], data[8], data[9], data[10], data[11], data[12]
        ])
    );
    assert_eq!(allocations(), 0);
    fai_drop(input);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[track_caller]
fn assert_read_rejected(offset: i64) {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "bytes_binary_tests::read_abort_worker", "--nocapture"])
        .env("FAI_BYTES_READ_TEST_OFFSET", offset.to_string())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "out-of-bounds read succeeded");
    assert!(stderr.contains("Bytes.unsafeGet: index out of bounds"), "{stderr}");
}

#[test]
fn read_abort_worker() {
    let Ok(offset) = std::env::var("FAI_BYTES_READ_TEST_OFFSET") else { return };
    let offset = offset.parse::<i64>().unwrap();
    let input = make_bytes(&[0; 8]);
    let _ = fai_bytes_read_i64_le_raw_borrowed(input, offset);
    std::process::exit(0);
}

#[test]
fn read_negative_offset_aborts() {
    assert_read_rejected(-1);
}

#[test]
fn read_minimum_offset_aborts() {
    assert_read_rejected(i64::MIN);
}

#[test]
fn read_maximum_offset_aborts() {
    assert_read_rejected(i64::MAX);
}

#[test]
fn read_truncated_window_aborts() {
    assert_read_rejected(1);
}

#[test]
fn uniform_abi_wrappers_consume_boxed_scalars_and_preserve_values() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let buf = fai_bytes_with_capacity(make_int(16));
    let buf = fai_bytes_push_f32_le(buf, fai_box_float(1.5_f64.to_bits() as i64));
    let buf = fai_bytes_push_i64_be(buf, make_int(i64::MIN));
    let f = fai_bytes_read_f32_le_borrowed(buf, make_int(0));
    let i = fai_bytes_read_i64_be_borrowed(buf, make_int(4));
    assert_eq!(read_float(f), 1.5_f64);
    assert_eq!(read_int(i), i64::MIN);
    fai_drop(f);
    fai_drop(i);
    fai_drop(buf);
    assert_eq!((live_count(), live_bytes()), baseline);
}
