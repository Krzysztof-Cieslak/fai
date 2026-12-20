//! Borrowed byte readers retain their owner and consume only scalar arguments.
use super::*;
use crate::tests::lock;

#[test]
fn delimiter_search_uses_byte_offsets_relative_to_the_view() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let text = make_str(&format!("&&{}&é&", "é".repeat(32)));
    let view = fai_string_substring(make_int(2), make_int(34), text);
    reset_allocations();
    assert_eq!(fai_string_byte_end_raw(view, i64::MIN, 38), 64);
    assert_eq!(fai_string_byte_end_raw(view, 1, 169), 1);
    assert_eq!(fai_string_byte_end_raw(view, 65, 38), 67);
    assert_eq!(fai_string_byte_end_raw(view, i64::MAX, 38), 67);
    assert_eq!(allocations(), 0);
    fai_drop(view);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn uniform_delimiter_search_consumes_full_width_indices_and_bytes() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let text = make_str("x\0");
    let missing = fai_string_byte_end_borrowed(text, make_int(i64::MIN), make_int(i64::MAX));
    assert_eq!(read_int(missing), 2);
    let end = fai_string_byte_end(text, make_int(0), make_int(0));
    assert_eq!(read_int(end), 1);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn searching_an_empty_string_ends_at_zero() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let end = fai_string_byte_end(make_str(""), make_int(-1), make_int(38));
    assert_eq!(read_int(end), 0);
    assert_eq!((live_count(), live_bytes()), before);
}

mod proptests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn delimiter_search_matches_a_clamped_byte_iterator(
            raw in any::<String>(),
            start in prop_oneof![-5i64..300, any::<i64>()],
            byte in prop_oneof![-2i64..260, any::<i64>()],
        ) {
            let _guard = lock();
            let expected = raw.bytes().enumerate()
                .find(|&(i,b)| i as i64 >= start && i64::from(b) == byte)
                .map_or(raw.len(), |(i,_)| i);
            let text = make_str(&raw);
            let found = fai_string_byte_end_raw(text, start, byte);
            fai_drop(text);
            prop_assert_eq!(found, expected as i64);
        }
    }
}

#[test]
fn utf8_byte_reader_keeps_continuations_distinct_from_missing_bytes() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let text = make_str("é\0");
    let byte = |offset| read_int(fai_string_byte_at_borrowed(text, make_int(offset)));
    assert_eq!([byte(0), byte(1), byte(2), byte(3)], [0xc3, 0xa9, 0, -1]);
    fai_drop(text);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn utf8_byte_reader_uses_the_visible_window_of_a_nested_view() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let text = make_str(&format!("x{}y", "é".repeat(80)));
    let middle = fai_string_substring(make_int(1), make_int(80), text);
    let tail = fai_string_drop(make_int(16), middle);
    assert_eq!(read_int(fai_string_byte_at_borrowed(tail, make_int(0))), 0xc3);
    assert_eq!(read_int(fai_string_byte_at_borrowed(tail, make_int(127))), 0xa9);
    assert_eq!(read_int(fai_string_byte_at(tail, make_int(128))), -1);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn utf8_byte_reader_releases_full_width_uniform_offsets() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let text = make_str("x");
    let low = fai_string_byte_at_borrowed(text, make_int(i64::MIN));
    let high = fai_string_byte_at(text, make_int(i64::MAX));
    assert_eq!((read_int(low), read_int(high)), (-1, -1));
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn utf8_byte_reader_releases_an_empty_owned_input() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    assert_eq!(read_int(fai_string_byte_at(make_str(""), make_int(0))), -1);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn borrowed_length_retains_its_buffer() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let bytes = make_bytes(&[0, 128, 255]);
    assert_eq!(read_int(fai_bytes_length_borrowed(bytes)), 3);
    // SAFETY: borrowed reading leaves the original reference live.
    assert_eq!(unsafe { bytes_bytes(bytes) }, [0, 128, 255]);
    fai_drop(bytes);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn borrowed_read_does_not_prevent_unique_append() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let bytes = make_bytes(&[0, 255]);
    assert_eq!(read_int(fai_bytes_get_borrowed(bytes, make_int(1))), 255);
    let result = fai_bytes_concat(bytes, make_bytes(&[128]));
    assert_eq!(result, bytes, "a read must not retain a hidden reference");
    // SAFETY: the result owns the appended buffer.
    assert_eq!(unsafe { bytes_bytes(result) }, [0, 255, 128]);
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn borrowed_read_consumes_a_boxed_index() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let bytes = make_bytes(&[255]);
    let index = alloc_obj(HEADER_SIZE + 8, &FAI_INT_DESC);
    // SAFETY: this valid uniform Int box has an initialized payload and one owner.
    unsafe { write_i64(index, INT_VALUE_OFFSET, 0) };
    assert_eq!(read_int(fai_bytes_get_borrowed(bytes, from_obj(index))), 255);
    assert_eq!(live_count(), baseline.0 + 1, "only the buffer remains live");
    fai_drop(bytes);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn borrowed_utf8_accepts_empty_and_multibyte_buffers() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let empty = make_bytes(&[]);
    let text = make_bytes("\0é😀".as_bytes());
    assert_eq!(fai_bytes_is_utf8_borrowed(empty), from_bool(true));
    assert_eq!(fai_bytes_is_utf8_borrowed(text), from_bool(true));
    fai_drop(empty);
    fai_drop(text);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn borrowed_utf8_rejects_invalid_bytes_without_consuming_them() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let bytes = make_bytes(&[0xf0, 0x9f]);
    assert_eq!(fai_bytes_is_utf8_borrowed(bytes), from_bool(false));
    assert_eq!(read_int(fai_bytes_get_borrowed(bytes, make_int(1))), 0x9f);
    fai_drop(bytes);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn owned_readers_release_their_buffers() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    assert_eq!(read_int(fai_bytes_length(make_bytes(&[0, 255]))), 2);
    assert_eq!(read_int(fai_bytes_get(make_bytes(&[255]), make_int(0))), 255);
    assert_eq!(fai_bytes_is_utf8(make_bytes(&[255])), from_bool(false));
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn shared_buffers_support_parallel_borrowed_readers() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let bytes = make_bytes(&[0, 127, 128, 255]);
    fai_mark_shared(bytes);
    let first = fai_dup(bytes);
    let second = fai_dup(bytes);
    let a = std::thread::spawn(move || {
        assert_eq!(read_int(fai_bytes_get_borrowed(first, make_int(2))), 128);
        assert_eq!(read_int(fai_bytes_length_borrowed(first)), 4);
        fai_drop(first);
    });
    let b = std::thread::spawn(move || {
        assert_eq!(fai_bytes_is_utf8_borrowed(second), from_bool(false));
        assert_eq!(read_int(fai_bytes_get_borrowed(second, make_int(3))), 255);
        fai_drop(second);
    });
    a.join().unwrap();
    b.join().unwrap();
    fai_drop(bytes);
    assert_eq!((live_count(), live_bytes()), baseline);
}
