//! Substring search borrows inputs and reports Unicode-scalar coordinates.
use super::*;
use crate::tests::lock;

#[test]
fn finding_a_unicode_separator_uses_scalar_coordinates() {
    let _guard = lock();
    let base = (live_count(), live_bytes());
    let source = make_str("é😀:a:b");
    let needle = make_str(":");
    reset_allocations();
    assert_eq!(read_int(fai_string_find_borrowed(needle, source)), 2);
    assert_eq!(allocations(), 0);
    assert_eq!(read_string(source), "é😀:a:b".as_bytes());
    fai_drop(source);
    fai_drop(needle);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn an_ascii_delimiter_after_a_long_unicode_prefix_uses_scalar_offsets() {
    let _guard = lock();
    let source = make_str(&format!("{}?#?", "é😀".repeat(4096)));
    assert_eq!(read_int(fai_string_find(make_str("?"), source)), 8192);
}

#[test]
fn a_single_nul_byte_matches_inside_utf8_text() {
    let _guard = lock();
    assert_eq!(read_int(fai_string_find(make_str("\0"), make_str("😀\0a"))), 1);
}

#[test]
fn a_view_does_not_search_past_its_end() {
    let _guard = lock();
    let source = make_str(&format!("{}#suffix", "x".repeat(96)));
    let view = fai_string_take(make_int(96), source);
    assert_eq!(read_int(fai_string_find(make_str("#"), view)), -1);
}

#[test]
fn absent_separator_does_not_build_pieces() {
    let _guard = lock();
    let source = make_str("unchanged");
    let needle = make_str(":");
    reset_allocations();
    assert_eq!(read_int(fai_string_find_borrowed(needle, source)), -1);
    assert_eq!(allocations(), 0);
    fai_drop(source);
    fai_drop(needle);
}

#[test]
fn empty_separator_matches_an_empty_source() {
    let _guard = lock();
    assert_eq!(read_int(fai_string_find(make_str(""), make_str(""))), 0);
}

#[test]
fn search_coordinates_are_relative_to_a_view() {
    let _guard = lock();
    let source = make_str(&format!("{}:tail", "é".repeat(64)));
    let view = fai_string_drop(make_int(32), source);
    assert_eq!(read_int(fai_string_find(make_str(":"), view)), 32);
}

mod proptests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn ascii_search_matches_scalar_positions(prefix in ".{0,128}", byte in 0u8..=127) {
            let _guard = lock();
            let before = (live_count(), live_bytes());
            let needle = char::from(byte);
            let source = format!("{prefix}{needle}end");
            let expected = source.chars().position(|ch| ch == needle).unwrap();
            let result = fai_string_find(make_str(&needle.to_string()), make_str(&source));
            prop_assert_eq!(read_int(result), expected as i64);
            prop_assert_eq!((live_count(), live_bytes()), before);
        }

        #[test]
        fn search_matches_standard_unicode_coordinates(source in ".{0,128}", needle in ".{0,12}") {
            let _guard = lock();
            let base = (live_count(), live_bytes());
            let expected = source.find(&needle).map_or(-1, |i| source[..i].chars().count() as i64);
            let result = read_int(fai_string_find(make_str(&needle), make_str(&source)));
            prop_assert_eq!(result, expected);
            prop_assert_eq!((live_count(), live_bytes()), base);
        }
    }
}
