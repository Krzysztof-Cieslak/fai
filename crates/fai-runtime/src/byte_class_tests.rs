//! Scalar/vector agreement, exact stopping positions and slice-boundary reads.

use super::{
    byte_class_table, fai_bytes_span_table, fai_string_bytes_all, fai_string_bytes_all_borrowed,
    fai_string_bytes_all_raw, fai_string_bytes_all_table, prefix, table_prefix,
};
use crate::tests::lock;
use crate::{allocations, fai_drop, from_bool, live_bytes, live_count, make_int, make_str};

const LETTER_A: [u64; 4] = [0, 1 << (b'a' - 64), 0, 0];

#[test]
fn mask_setup_runs_once_for_the_selected_vector_scanner() {
    let mut setups = 0;
    let input = [b'a'; 513];
    let consumed = super::vector_prefix(&input[1..], || {
        setups += 1;
        super::tables(LETTER_A)
    });
    // Scalar fallback consumes no vectors and needs neither mask.
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    let expected = usize::from(std::arch::is_x86_feature_detected!("ssse3"));
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    let expected = usize::from(std::arch::is_aarch64_feature_detected!("neon"));
    #[cfg(any(miri, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
    let expected = 0usize;
    assert_eq!((setups, consumed), (expected, expected * 512));
}

#[test]
fn compiled_and_dynamic_masks_agree_on_a_high_byte_after_the_scalar_prefix() {
    let words = [0, 0, 0, 1 << 63];
    let mut bytes = [255; 515];
    bytes[510] = 254;
    let window = &bytes[1..];
    assert_eq!(prefix(window, words), 509);
    assert_eq!(table_prefix(window, &byte_class_table(words)), 509);
}

#[test]
fn literal_class_borrows_the_exact_view() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let source = make_str(&format!("\n{}\r", "é".repeat(99)));
    let slice = crate::fai_string_substring(make_int(1), make_int(99), source);
    let table = byte_class_table([0, 0, 1 << 41, 8]);
    let before = allocations();
    assert_eq!(fai_string_bytes_all_table(slice, &table), from_bool(true));
    assert_eq!(allocations(), before);
    assert_eq!(crate::read_string(slice), "é".repeat(99).as_bytes());
    fai_drop(slice);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn literal_class_clamps_the_full_signed_range() {
    let _guard = lock();
    let bytes = crate::make_bytes(&[63, 64, 127, 128, 191, 192, 255, 0]);
    let table = byte_class_table([1 << 63, (1 << 63) | 1, (1 << 63) | 1, (1 << 63) | 1]);
    assert_eq!(fai_bytes_span_table(bytes, i64::MIN, i64::MAX, &table), 7);
    fai_drop(bytes);
}

#[test]
fn reversed_literal_class_span_returns_its_clamped_start() {
    let _guard = lock();
    let bytes = crate::make_bytes(b"abc");
    assert_eq!(fai_bytes_span_table(bytes, i64::MAX, i64::MIN, &byte_class_table([0; 4])), 3);
    fai_drop(bytes);
}

#[test]
fn literal_class_rejects_a_byte_at_the_first_vector_boundary() {
    let mut bytes = [b'a'; 64];
    bytes[16] = b'b';
    assert_eq!(table_prefix(&bytes, &byte_class_table(LETTER_A)), 16);
}

#[test]
fn literal_class_rejects_the_final_lane_before_a_tail() {
    let mut bytes = [b'a'; 67];
    bytes[63] = b'b';
    assert_eq!(table_prefix(&bytes, &byte_class_table(LETTER_A)), 63);
}

#[test]
fn literal_class_preserves_an_unaligned_exclusive_end() {
    let _guard = lock();
    let bytes = crate::make_bytes(&[b'a'; 99]);
    let table = byte_class_table(LETTER_A);
    assert_eq!(fai_bytes_span_table(bytes, 3, 98, &table), 98);
    fai_drop(bytes);
}

#[test]
fn literal_class_has_no_byte_to_test_in_empty_text() {
    let _guard = lock();
    let empty = make_str("");
    assert_eq!(fai_string_bytes_all_table(empty, &byte_class_table([0; 4])), from_bool(true));
    fai_drop(empty);
}

#[test]
fn empty_string_passes_an_empty_class() {
    let _guard = lock();
    let value = make_str("");
    assert_eq!(fai_string_bytes_all_raw(value, 0, 0, 0, 0), from_bool(true));
    fai_drop(value);
}

#[test]
fn utf8_continuation_bytes_must_also_match() {
    let _guard = lock();
    let value = make_str("é");
    // The leading byte is 0xc3 and the continuation is 0xa9.
    assert_eq!(fai_string_bytes_all_raw(value, 0, 0, 0, 8), from_bool(false));
    assert_eq!(fai_string_bytes_all_raw(value, 0, 0, 1 << 41, 8), from_bool(true));
    fai_drop(value);
}

#[test]
fn utf8_class_borrows_only_the_slice_window_without_storage() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let source = make_str(&format!("\n{}\r", "a".repeat(777)));
    let slice = crate::fai_string_substring(make_int(1), make_int(777), source);
    let before = allocations();
    assert_eq!(fai_string_bytes_all_raw(slice, 0, 1 << 33, 0, 0), from_bool(true));
    assert_eq!(allocations(), before);
    assert_eq!(crate::read_string(slice), vec![b'a'; 777]);
    fai_drop(slice);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn uniform_utf8_class_consumes_wide_words_and_keeps_the_string() {
    let _guard = lock();
    let text = make_str("?\u{7f}");
    let baseline = (live_count(), live_bytes());
    let [a, b, c, d] = [i64::MIN, i64::MIN, i64::MAX, i64::MAX].map(make_int);
    assert_eq!(fai_string_bytes_all_borrowed(text, a, b, c, d), from_bool(true));
    assert_eq!((live_count(), live_bytes()), baseline);
    assert_eq!(crate::read_string(text), b"?\x7f");
    fai_drop(text);
}

#[test]
fn owned_utf8_class_releases_every_input_on_rejection() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let [a, b, c, d] = [i64::MAX; 4].map(make_int);
    assert_eq!(fai_string_bytes_all(make_str("?"), a, b, c, d), from_bool(false));
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[track_caller]
fn rejected_at(length: usize, index: usize) {
    let mut bytes = vec![b'a'; length];
    bytes[index] = b'b';
    assert_eq!(prefix(&bytes, LETTER_A), index);
}

#[test]
fn empty_input_has_an_empty_prefix() {
    assert_eq!(prefix(&[], [u64::MAX; 4]), 0);
}

#[test]
fn rejection_at_the_scalar_prefix_end_stops_before_vector_setup() {
    rejected_at(640, 127);
}

#[test]
fn rejection_at_the_first_vector_byte_is_exact() {
    rejected_at(640, 128);
}

#[test]
fn rejection_at_the_last_vector_lane_is_exact() {
    rejected_at(512, 511);
}

#[test]
fn rejection_in_the_scalar_tail_is_exact() {
    rejected_at(513, 512);
}

#[test]
fn a_valid_vector_prefix_and_scalar_tail_reach_the_end() {
    assert_eq!(prefix(&[b'a'; 777], LETTER_A), 777);
}

#[test]
fn unaligned_slices_keep_relative_positions() {
    let mut bytes = [b'a'; 800];
    bytes[700] = b'b';
    assert_eq!(prefix(&bytes[5..790], LETTER_A), 695);
}

#[test]
fn an_empty_class_rejects_a_long_input_immediately() {
    assert_eq!(prefix(&[0; 640], [0; 4]), 0);
}

#[test]
fn all_members_of_a_mixed_class_use_the_correct_word_and_bit() {
    let words = [0x8102040810204081, 0x0182442818244281, 0xdeadbeef01234567, 0x09876543fedcba10];
    let observed: [bool; 256] =
        std::array::from_fn(|byte| prefix(&[byte as u8; 640], words) == 640);
    let expected = std::array::from_fn(|byte| words[byte / 64] & (1 << (byte % 64)) != 0);
    assert_eq!(observed, expected);
}

#[test]
fn a_full_class_accepts_every_byte_in_vector_lanes() {
    let bytes: Vec<_> = (0..=255).cycle().take(1024).collect();
    assert_eq!(prefix(&bytes, [u64::MAX; 4]), bytes.len());
}

#[cfg(all(unix, not(miri)))]
mod guarded {
    use super::*;

    struct Mapping {
        pointer: *mut libc::c_void,
        size: usize,
    }

    impl Drop for Mapping {
        fn drop(&mut self) {
            // SAFETY: this object owns the complete mapping until it is dropped.
            unsafe { libc::munmap(self.pointer, self.size) };
        }
    }

    #[track_caller]
    fn check(length: usize) {
        // SAFETY: sysconf has no pointer arguments; the other calls use a fresh
        // two-page mapping. Only its first page is exposed as an initialized slice.
        unsafe {
            let page = usize::try_from(libc::sysconf(libc::_SC_PAGESIZE)).unwrap();
            assert!(length <= page);
            let pointer = libc::mmap(
                std::ptr::null_mut(),
                page * 2,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            );
            assert_ne!(pointer, libc::MAP_FAILED);
            let mapping = Mapping { pointer, size: page * 2 };
            let end = pointer.cast::<u8>().add(page);
            assert_eq!(libc::mprotect(end.cast(), page, libc::PROT_NONE), 0);
            let start = end.sub(length);
            std::ptr::write_bytes(start, b'a', length);
            let table = byte_class_table(LETTER_A);
            assert_eq!(prefix(std::slice::from_raw_parts(start, length), LETTER_A), length);
            assert_eq!(table_prefix(std::slice::from_raw_parts(start, length), &table), length);
            end.sub(1).write(b'b');
            assert_eq!(prefix(std::slice::from_raw_parts(start, length), LETTER_A), length - 1);
            assert_eq!(table_prefix(std::slice::from_raw_parts(start, length), &table), length - 1);
            drop(mapping);
        }
    }

    #[test]
    fn literal_table_short_prefix_ends_before_an_inaccessible_page() {
        check(63);
    }

    #[test]
    fn literal_table_first_vector_scan_stops_at_the_page_boundary() {
        check(64);
    }

    #[test]
    fn short_scan_ends_before_an_inaccessible_page() {
        check(511);
    }

    #[test]
    fn exact_vector_end_does_not_load_the_next_page() {
        check(512);
    }

    #[test]
    fn single_byte_tail_does_not_load_the_next_page() {
        check(513);
    }

    #[test]
    fn unaligned_vector_scan_ends_before_an_inaccessible_page() {
        check(777);
    }
}

mod proptests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn compiled_membership_matches_all_four_arbitrary_words(
            words in any::<[u64; 4]>(),
            bytes in prop::collection::vec(any::<u8>(), 0..256),
        ) {
            let table = byte_class_table(words);
            let allowed = |b: u8| words[usize::from(b / 64)] & (1 << (b % 64)) != 0;
            let expected: [u8; 256] = std::array::from_fn(|b| u8::from(allowed(b as u8)));
            prop_assert_eq!(&table[..256], &expected);
            prop_assert_eq!(table_prefix(&bytes, &table), bytes.iter().take_while(|&&b| allowed(b)).count());
        }

        #[test]
        fn string_bytes_all_checks_every_utf8_byte(
            text in any::<String>(), words in any::<[i64; 4]>(),
        ) {
            let expected = text.bytes().all(|b| words[usize::from(b / 64)] & (1 << (b % 64)) != 0);
            let _guard = lock();
            let value = make_str(&text);
            let [a, b, c, d] = words;
            let actual = fai_string_bytes_all_raw(value, a, b, c, d);
            fai_drop(value);
            prop_assert_eq!(actual, from_bool(expected));
        }

        #[test]
        fn long_class_prefixes_match_ordered_set_membership(
            allowed in prop::collection::btree_set(any::<u8>(), 1..=256),
            indices in prop::collection::vec(any::<u8>(), 512..2048),
            tail in prop::collection::vec(any::<u8>(), 0..64),
            alignment in 0usize..16,
        ) {
            let members: Vec<_> = allowed.iter().copied().collect();
            let mut words = [0u64; 4];
            for &byte in &members {
                words[usize::from(byte / 64)] |= 1 << (byte % 64);
            }
            let mut storage = vec![0; alignment];
            storage.extend(indices.into_iter().map(|index| members[usize::from(index) % members.len()]));
            storage.extend(tail);
            let bytes = &storage[alignment..];
            let expected = bytes.iter().position(|byte| !allowed.contains(byte)).unwrap_or(bytes.len());
            prop_assert_eq!(prefix(bytes, words), expected);
            prop_assert_eq!(table_prefix(bytes, &byte_class_table(words)), expected);
        }
    }
}
