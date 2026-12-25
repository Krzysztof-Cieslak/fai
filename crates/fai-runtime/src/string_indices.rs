//! Raw and uniform slicing, including full-width and clamped indices.

use super::*;

fn checked(operation: impl FnOnce(Value) -> Value, expected: &[u8]) {
    let _guard = tests::lock();
    let baseline = (live_count(), live_bytes());
    let result = operation(make_string(b"abc"));
    assert_eq!(read_string(result), expected);
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn take_releases_a_maximum_index() {
    checked(|text| fai_string_take(make_int(i64::MAX), text), b"abc");
}

#[test]
fn take_releases_a_minimum_index() {
    checked(|text| fai_string_take(make_int(i64::MIN), text), b"");
}

#[test]
fn drop_releases_a_maximum_index() {
    checked(|text| fai_string_drop(make_int(i64::MAX), text), b"");
}

#[test]
fn drop_releases_a_minimum_index() {
    checked(|text| fai_string_drop(make_int(i64::MIN), text), b"abc");
}

#[test]
fn substring_releases_a_maximum_length() {
    checked(|text| fai_string_substring(imm_int(0), make_int(i64::MAX), text), b"abc");
}

#[test]
fn substring_releases_both_references_to_a_shared_index_box() {
    checked(
        |text| {
            let index = make_int(i64::MAX);
            fai_string_substring(fai_dup(index), index, text)
        },
        b"",
    );
}

#[test]
fn a_negative_start_still_counts_toward_the_substring_length() {
    let _guard = tests::lock();
    let text = fai_string_substring_raw(-2, 4, make_str("é🙂x"));
    assert_eq!(read_string(text), "é🙂".as_bytes());
    fai_drop(text);
}

#[test]
fn a_huge_length_saturates_after_a_unicode_start() {
    let _guard = tests::lock();
    let text = fai_string_substring_raw(2, i64::MAX, make_str("a🙂éλ"));
    assert_eq!(read_string(text), "éλ".as_bytes());
    fai_drop(text);
}

#[test]
fn a_long_substring_of_a_view_stays_inside_its_window() {
    let _guard = tests::lock();
    let baseline = (live_count(), live_bytes());
    let input = make_str(&format!("前{}後", "🦀ö".repeat(512)));
    let view = fai_string_substring_raw(1, 1024, fai_dup(input));
    let result = fai_string_substring_raw(511, i64::MAX, view);
    fai_drop(input);
    assert_eq!(read_string(result), format!("ö{}", "🦀ö".repeat(256)).as_bytes());
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn raw_prefix_and_suffix_keep_a_shared_source_alive() {
    let _guard = tests::lock();
    let baseline = (live_count(), live_bytes());
    let text = fai_mark_shared(make_str(&"a🙂".repeat(128)));
    let left = fai_string_take_raw(128, fai_dup(text));
    let right = fai_string_drop_raw(128, text);
    assert_eq!(read_string(left), "a🙂".repeat(64).as_bytes());
    fai_drop(left);
    assert_eq!(read_string(right), "a🙂".repeat(64).as_bytes());
    fai_drop(right);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn raw_full_width_byte_slice_transfers_the_complete_input() {
    let _guard = tests::lock();
    let data = make_bytes(&[0, 255, 8]);
    let before = allocations();
    let output = fai_bytes_slice_raw(i64::MIN, i64::MAX, data);
    assert_eq!(output, data);
    assert_eq!(allocations(), before);
    fai_drop(output);
}

#[test]
fn borrowed_full_byte_range_outlives_the_shared_source() {
    let _guard = tests::lock();
    let baseline = (live_count(), live_bytes());
    let input = fai_mark_shared(make_bytes(&[0, 255, 8]));
    let before = allocations();
    let output = fai_bytes_slice_raw_borrowed(i64::MIN, i64::MAX, input);
    assert_eq!(input, output);
    assert_eq!(allocations(), before);
    fai_drop(input);
    assert_eq!(fai_bytes_get_borrowed(output, imm_int(1)), imm_int(255));
    fai_drop(output);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn borrowed_byte_window_does_not_retain_the_large_buffer() {
    let _guard = tests::lock();
    let baseline = (live_count(), live_bytes());
    let input = make_bytes(&[255; 65536]);
    let output = fai_bytes_slice_raw_borrowed(6, 8, input);
    assert_ne!(output, input);
    assert_eq!(fai_bytes_length_borrowed(input), imm_int(65536));
    fai_drop(input);
    assert!(live_bytes() - baseline.1 < 128);
    assert_eq!(fai_bytes_length(output), imm_int(2));
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn a_borrowed_reversed_byte_range_keeps_its_input() {
    let _guard = tests::lock();
    let baseline = (live_count(), live_bytes());
    let input = make_bytes(&[2, 3]);
    let output = fai_bytes_slice_raw_borrowed(i64::MAX, i64::MIN, input);
    assert_eq!(fai_bytes_length(output), imm_int(0));
    assert_eq!(fai_bytes_length(input), imm_int(2));
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn text_windows_validate_only_the_selected_bytes() {
    let _guard = tests::lock();
    let baseline = (live_count(), live_bytes());
    let input = fai_mark_shared(make_bytes(&[255, 0xce, 0xbb, 0, 254]));
    let output = fai_bytes_text_raw_borrowed(1, 4, input);
    assert_ne!(input, output);
    assert_eq!(fai_bytes_length_borrowed(input), imm_int(5));
    fai_drop(input);
    // SAFETY: the selected window is valid UTF-8 and still owned by `output`.
    unsafe {
        assert_eq!(string_str(output), "λ\0");
        assert!(!string_is_ascii(output));
    }
    fai_drop(output);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn a_truncated_utf8_scalar_needs_no_result_allocation() {
    let _guard = tests::lock();
    let baseline = (live_count(), live_bytes());
    let input = make_bytes("a🍎b".as_bytes());
    let before = allocations();
    assert_eq!(fai_bytes_text_raw(0, 4, input), FAI_UNIT);
    assert_eq!(allocations(), before);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn full_text_window_can_take_a_unique_byte_buffer() {
    let _guard = tests::lock();
    let baseline = (live_count(), live_bytes());
    let input = make_bytes(b"shared layout");
    let output = fai_bytes_text_raw(i64::MIN, i64::MAX, input);
    assert_eq!(output, input);
    // SAFETY: the full-width result owns the retagged String.
    unsafe {
        assert_eq!(object_kind(as_obj(output)), KIND_STRING);
        assert!(string_is_ascii(output));
        assert_eq!(string_str(output), "shared layout");
    }
    fai_drop(output);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn full_text_window_keeps_a_retained_byte_alias_intact() {
    let _guard = tests::lock();
    let baseline = (live_count(), live_bytes());
    let input = make_bytes("text λ".as_bytes());
    let output = fai_bytes_text_raw(-1, 7, fai_dup(input));
    assert_ne!(output, input);
    // SAFETY: both owners remain alive and have independent descriptors.
    unsafe {
        assert_eq!(object_kind(as_obj(input)), KIND_BYTES);
        assert_eq!(string_str(output), "text λ");
        assert_eq!(bytes_bytes(input), "text λ".as_bytes());
    }
    fai_drop(input);
    fai_drop(output);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn reversed_text_window_inside_a_scalar_is_a_valid_empty_string() {
    let _guard = tests::lock();
    let baseline = (live_count(), live_bytes());
    let result = fai_bytes_text_raw(1, i64::MIN, make_bytes("λ".as_bytes()));
    assert_ne!(result, FAI_UNIT);
    assert_eq!(fai_string_length(result), imm_int(0));
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn uniform_byte_slice_releases_shared_wide_bounds_on_a_reversed_range() {
    let _guard = tests::lock();
    let baseline = (live_count(), live_bytes());
    let end = make_int(i64::MIN);
    let retained = fai_dup(end);
    let empty = fai_bytes_slice(make_int(i64::MAX), end, make_bytes(&[0, 255, 8]));
    assert_eq!(fai_bytes_length(empty), imm_int(0));
    assert_eq!(read_int(retained), i64::MIN);
    fai_drop(retained);
    assert_eq!((live_count(), live_bytes()), baseline);
}

mod proptests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn text_slices_match_independently_decoding_the_clamped_range(
            input in prop::collection::vec(any::<u8>(), 0..1024),
            start in prop_oneof![-20i64..1050, any::<i64>()],
            end in prop_oneof![-20i64..1050, any::<i64>()],
        ) {
            let lo = start.clamp(0, input.len() as i64) as usize;
            let hi = end.clamp(lo as i64, input.len() as i64) as usize;
            let expected = std::str::from_utf8(&input[lo..hi]).ok();
            let _guard = tests::lock();
            let baseline = (live_count(), live_bytes());
            let source = make_bytes(&input);
            let borrowed = fai_bytes_text_raw_borrowed(start, end, source);
            // SAFETY: borrowing the range leaves the complete source live.
            let original = unsafe { bytes_bytes(source) };
            prop_assert_eq!(original, &input[..]);
            let owned = fai_bytes_text_raw(start, end, source);
            let decoded = |result| {
                // SAFETY: nonempty option representations own valid UTF-8.
                (result != FAI_UNIT).then(|| unsafe { string_bytes(result) }.to_vec())
            };
            let want = expected.map(|s| s.as_bytes().to_vec());
            let a = decoded(borrowed);
            let b = decoded(owned);
            fai_drop(borrowed);
            fai_drop(owned);
            prop_assert_eq!(&a, &want);
            prop_assert_eq!(&b, &want);
            prop_assert_eq!((live_count(), live_bytes()), baseline);
        }

        #[test]
        fn borrowed_byte_ranges_match_the_original_snapshot(
            input in prop::collection::vec(any::<u8>(), 0..1024),
            start in prop_oneof![-20i64..1050, any::<i64>()],
            end in prop_oneof![-20i64..1050, any::<i64>()],
        ) {
            let lo = start.clamp(0, input.len() as i64) as usize;
            let hi = end.clamp(lo as i64, input.len() as i64) as usize;
            let _guard = tests::lock();
            let baseline = (live_count(), live_bytes());
            let source = make_bytes(&input);
            let output = fai_bytes_slice_raw_borrowed(start, end, source);
            // SAFETY: the source and result are owned Bytes at their respective reads.
            let original = unsafe { bytes_bytes(source).to_vec() };
            fai_drop(source);
            // SAFETY: the slice result retains its own storage.
            let result = unsafe { bytes_bytes(output).to_vec() };
            fai_drop(output);
            prop_assert_eq!(original, &input[..]);
            prop_assert_eq!(result, &input[lo..hi]);
            prop_assert_eq!((live_count(), live_bytes()), baseline);
        }

        #[test]
        fn raw_substrings_match_independently_clipped_scalar_ranges(
            chars in prop::collection::vec(any::<char>(), 0..1024),
            start in prop_oneof![-50i64..1100, any::<i64>()],
            len in prop_oneof![-50i64..1100, any::<i64>()],
        ) {
            let clip = |n: i128| n.clamp(0, chars.len() as i128) as usize;
            let a = clip(start.into());
            let b = clip(i128::from(start) + i128::from(len)).max(a);
            let expected: String = chars[a..b].iter().collect();
            let text: String = chars.iter().collect();
            let _guard = tests::lock();
            let baseline = (live_count(), live_bytes());
            let piece = fai_string_substring_raw(start, len, make_str(&text));
            let actual = read_string(piece);
            fai_drop(piece);
            prop_assert_eq!(actual, expected.as_bytes());
            prop_assert_eq!((live_count(), live_bytes()), baseline);
        }

        #[test]
        fn arbitrary_owned_indices_are_released(count in any::<i64>()) {
            let _guard = tests::lock();
            let baseline = (live_count(), live_bytes());
            let text = "aé😀z";
            let prefix = fai_string_take(make_int(count), make_string(text.as_bytes()));
            let suffix = fai_string_drop(make_int(count), make_string(text.as_bytes()));
            let count = usize::try_from(count.max(0)).unwrap_or(usize::MAX);
            let expected_prefix: String = text.chars().take(count).collect();
            let expected_suffix: String = text.chars().skip(count).collect();
            prop_assert_eq!(read_string(prefix), expected_prefix.as_bytes());
            prop_assert_eq!(read_string(suffix), expected_suffix.as_bytes());
            fai_drop(prefix);
            fai_drop(suffix);
            prop_assert_eq!((live_count(), live_bytes()), baseline);
        }
    }
}
