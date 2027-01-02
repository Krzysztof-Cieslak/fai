//! Structural-hash runtime unit tests for [`fai_hash`]/[`fai_hash_borrowed`].
//!
//! The central invariant is that hashing agrees with structural equality:
//! `fai_equal(a, b)` ⇒ `fai_hash(a) == fai_hash(b)`. These tests exercise that
//! across every value kind (immediates, boxed `Int`/`Float`, inline-vs-slice
//! `String`, data cells, arrays, the niche `None` sentinel), plus the result
//! shape (a non-negative immediate) and the ownership convention (the consuming
//! form releases its operand; the borrowing form does not). Every test holds the
//! global [`lock`] and asserts reference-count balance (the live count returns to
//! its start); the counter is compiled in only under `debug_assertions`, the
//! default for `cargo test`.

use super::*;
use crate::tests::lock;

/// A value just past the 63-bit immediate range, so it must be boxed.
const BIG: i64 = 1 << 62;

/// Builds a boxed data cell with constructor `tag` and the given fields (ownership
/// of each field transfers in), via the constructor primitive.
fn data(tag: i64, fields: &[Value]) -> Value {
    // SAFETY: `fields` points to `fields.len()` owned values.
    unsafe { fai_make_data(tag, fields.len() as i64, fields.as_ptr()) }
}

/// Builds an array from `elems` (ownership of each transfers in).
fn arr(elems: &[Value]) -> Value {
    let mut a = fai_array_with_capacity(imm_int(elems.len() as i64));
    for &e in elems {
        a = fai_array_push(a, e);
    }
    a
}

#[cfg(not(miri))]
#[track_caller]
fn small_stack(test: fn()) {
    // A stack overflow aborts the process. Isolate the constrained stack
    // even when running this module with the standard Rust test harness.
    const CHILD: &str = "FAI_STRUCTURAL_WALK_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let current = std::thread::current();
        let name = current.name().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stdout).contains("walk completed"), "{result:?}");
        return;
    }
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            let before = (live_count(), live_bytes());
            test();
            assert_eq!((live_count(), live_bytes()), before);
            println!("walk completed");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(not(miri))]
fn list(last: i64) -> Value {
    let mut tail = data(1, &[imm_int(last), imm_int(0)]);
    for i in (0..31_752).rev() {
        tail = data(1, &[imm_int(i), tail]);
    }
    tail
}

#[cfg(not(miri))]
#[test]
fn deep_equality_on_a_small_stack() {
    small_stack(|| {
        let left = list(31_752);
        let right = list(31_752);
        let different = list(-1);
        let allocated = allocations();
        assert_eq!(fai_equal_borrowed(left, right), from_bool(true));
        assert_eq!(fai_equal(left, different), from_bool(false));
        assert_eq!(allocations(), allocated);
        fai_drop(right);
    });
}

#[cfg(not(miri))]
#[test]
fn ordering_reaches_the_last_element_on_a_small_stack() {
    small_stack(|| {
        let left = list(-1);
        let right = list(0);
        assert_eq!(fai_compare_borrowed(left, right), imm_int(-1));
        assert_eq!(fai_compare(right, left), imm_int(1));
    });
}

#[cfg(not(miri))]
#[test]
fn hashing_finishes_each_list_link_in_reverse_on_a_small_stack() {
    small_stack(|| {
        let seed = mix64(1 ^ 2u64.rotate_left(32));
        let expected =
            (0..31_753).rev().fold(0, |tail, x| mix64(hash_combine(hash_combine(seed, x), tail)));
        let value = list(31_752);
        assert_eq!(values_hash(value), expected);
        assert_eq!(fai_hash(value), hash_to_imm(expected));
    });
}

#[cfg(not(miri))]
#[test]
fn nested_arrays_resume_unfinished_fields_after_deep_descent() {
    small_stack(|| {
        let build = |outer| {
            let mut tree = imm_int(0);
            for i in 0..31_753 {
                tree = data(1, &[arr(&[tree, imm_int(0)]), imm_int(i)]);
            }
            data(1, &[arr(&[tree]), imm_int(outer)])
        };
        let a = build(0);
        let b = build(1);
        assert_eq!(fai_equal_borrowed(a, b), from_bool(false));
        assert_eq!(fai_compare_borrowed(a, b), imm_int(-1));
        assert_ne!(fai_hash(a), fai_hash(b));
    });
}

#[test]
fn array_lengths_break_ties_only_after_an_equal_nested_prefix() {
    let _guard = lock();
    let before = live_count();
    let first = data(1, &[imm_int(9)]);
    let short = arr(&[fai_dup(first)]);
    let long = arr(&[first, imm_int(0)]);
    let smaller = arr(&[data(1, &[imm_int(8)]), imm_int(0)]);
    assert_eq!(fai_compare_borrowed(short, long), imm_int(-1));
    assert_eq!(fai_compare(short, smaller), imm_int(1));
    fai_drop(long);
    assert_eq!(live_count(), before);
}

#[test]
fn a_mismatch_skips_the_function_in_the_next_sibling() {
    let _guard = lock();
    let before = live_count();
    let function = (&raw const FAI_INT_SUB_CLOSURE) as usize as Value;
    let left = data(2, &[arr(&[imm_int(1)]), function]);
    let right = data(2, &[arr(&[imm_int(2)]), function]);
    assert!(!values_equal(left, right));
    assert_eq!(fai_compare(left, right), imm_int(-1));
    assert_eq!(live_count(), before);
}

#[test]
fn nested_immediate_pairs_compare_signed_fields_before_their_siblings() {
    let _guard = lock();
    let before = live_count();
    let left = data(2, &[data(0, &[imm_int(-1), imm_int(-3)]), imm_int(9)]);
    let right = data(2, &[data(0, &[imm_int(-1), imm_int(2)]), imm_int(-2)]);
    let pair_hash = mix64(hash_combine(hash_combine(mix64(2u64 << 32), u64::MAX), -3_i64 as u64));
    assert_eq!(
        values_hash(left),
        mix64(hash_combine(hash_combine(mix64((2u64 << 32) ^ 2), pair_hash), 9))
    );
    assert!(!values_equal(left, right));
    assert_eq!(fai_compare(left, right), imm_int(-1));
    assert_eq!(live_count(), before);
}

#[test]
fn a_nontrivial_first_field_retains_unequal_immediate_siblings() {
    let _guard = lock();
    let before = live_count();
    let wrap = |x| data(1, &[arr(&[imm_int(42)]), imm_int(x)]);
    let a = wrap(-5);
    let b = wrap(-4);
    assert!(!values_equal(a, b));
    assert_eq!(fai_compare(b, a), imm_int(1));
    assert_eq!(live_count(), before);
}

#[test]
fn raw_slots_after_a_saved_cursor_match_boxed_float_bits() {
    let _guard = lock();
    let before = live_count();
    let bits = 0xfff8_0000_0000_0002_u64 as i64;
    let mut fields = [imm_int(0); 66];
    fields[0] = data(2, &[imm_int(4)]);
    fields[63] = bits;
    fields[65] = make_int(i64::MIN);
    let descriptor = intern_data_descriptor(1 << 63);
    // SAFETY: slot 63 holds raw bits and all other fields are owned uniform values.
    let raw = unsafe { fai_make_data_scalar(descriptor, 3, 66, fields.as_ptr()) };
    fields[0] = data(2, &[imm_int(4)]);
    fields[63] = fai_box_float(bits);
    fields[65] = make_int(i64::MIN);
    let boxed = data(3, &fields);
    assert!(values_equal(raw, boxed));
    assert_eq!(values_compare(raw, boxed), std::cmp::Ordering::Equal);
    assert_eq!(fai_hash(raw), fai_hash(boxed));
    assert_eq!(live_count(), before);
}

#[test]
fn hash_result_is_a_nonnegative_immediate() {
    let _g = lock();
    let base = live_count();
    // A boxed operand still yields an immediate (odd low bit) that is non-negative.
    let h = fai_hash(fai_box_int(BIG));
    assert_eq!(h & 1, 1, "a hash is an immediate Int");
    assert!(h >> 1 >= 0, "a hash is non-negative");
    assert_eq!(live_count(), base, "the consuming form releases its operand");
}

#[test]
fn hash_is_deterministic() {
    let _g = lock();
    let base = live_count();
    let s1 = fai_int_to_string(imm_int(123_456));
    let s2 = fai_int_to_string(imm_int(123_456));
    assert_eq!(
        fai_hash_borrowed(s1),
        fai_hash_borrowed(s2),
        "equal strings hash equally and deterministically"
    );
    fai_drop(s1);
    fai_drop(s2);
    assert_eq!(live_count(), base, "the borrowing form leaves operands to the caller");
}

#[test]
fn distinct_small_ints_hash_distinctly() {
    // The immediate path is `mix64(payload)`, and `mix64` is a bijection, so a few
    // distinct small ints never collide once reduced (they differ in low bits).
    let _g = lock();
    let mut seen = std::collections::HashSet::new();
    for n in -8..=8 {
        assert!(seen.insert(fai_hash(imm_int(n))), "no collision among small ints (n = {n})");
    }
}

#[test]
fn boxed_int_hash_is_deterministic() {
    let _g = lock();
    let base = live_count();
    // Two separately-boxed copies of the same overflowed value hash equally.
    assert_eq!(fai_hash(fai_box_int(BIG)), fai_hash(fai_box_int(BIG)));
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn inline_string_and_slice_view_hash_equal() {
    let _g = lock();
    let base = live_count();
    // A 40-byte content `C` reached two ways: an inline buffer, and a slice view of
    // `C` inside a longer base. `drop 4` over a 44-byte base keeps a 40-byte
    // suffix, which is large enough (≥ 32, and 40*4 ≥ 44) to be returned as a view.
    let mut prefixed = make_string(b"bbbb");
    prefixed = fai_string_concat(prefixed, make_string(&[b'a'; 40]));
    let view = fai_string_drop(imm_int(4), prefixed); // a borrowing slice view of 40 'a's
    // SAFETY: `view` is a boxed string-like value.
    assert!(unsafe { is_string_slice(view) }, "the suffix is retained as a slice view, not copied");
    let inline = make_string(&[b'a'; 40]);
    assert_eq!(comparable_kind(view), Some(KIND_STRING_SLICE));
    assert_eq!(comparable_kind(inline), Some(KIND_STRING));
    assert_eq!(
        fai_equal_borrowed(view, inline),
        3,
        "the view and the inline string are equal by content"
    );
    assert_eq!(
        fai_hash_borrowed(view),
        fai_hash_borrowed(inline),
        "equal strings hash equally regardless of inline-vs-slice representation"
    );
    fai_drop(view);
    fai_drop(inline);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn equal_binary_and_text_content_still_has_distinct_kinds() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let bytes = make_bytes(b"a\0b");
    let text = make_str("a\0b");
    assert_eq!(comparable_kind(bytes), Some(KIND_BYTES));
    assert!(!values_equal(bytes, text));
    assert!(!values_equal(text, bytes));
    fai_drop(text);
    fai_drop(bytes);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn a_boxed_integer_and_an_immediate_keep_numeric_order_in_both_directions() {
    let _guard = lock();
    let before = live_count();
    let boxed = make_int(i64::MIN);
    let small = imm_int(-1);
    assert_eq!(comparable_kind(small), None);
    assert_eq!(comparable_kind(boxed), Some(KIND_INT));
    assert!(!values_equal(small, boxed));
    assert_eq!(values_compare(boxed, small), std::cmp::Ordering::Less);
    assert_eq!(values_compare(small, boxed), std::cmp::Ordering::Greater);
    fai_drop(boxed);
    assert_eq!(live_count(), before);
}

#[test]
fn structural_keys_stay_equal_during_shared_count_updates() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let key = fai_mark_shared(data(1, &[make_str("clé"), make_int(i64::MAX)]));
    let expected = data(1, &[make_str("clé"), make_int(i64::MAX)]);
    let other = fai_dup(key);
    let task = std::thread::spawn(move || {
        for _ in 0..32 {
            fai_drop(fai_dup(other));
        }
        fai_drop(other);
    });
    for _ in 0..32 {
        assert_eq!(comparable_kind(key), Some(KIND_DATA));
        assert!(values_equal(key, expected));
        assert_eq!(values_hash(key), values_hash(expected));
    }
    task.join().unwrap();
    fai_drop(expected);
    fai_drop(key);
    assert_eq!((live_count(), live_bytes()), before);
}

#[cfg(not(miri))]
#[test]
fn polymorphic_key_worker() {
    let Ok(mode) = std::env::var("FAI_FUNCTION_KEY_TEST") else { return };
    let function = (&raw const FAI_INT_SUB_CLOSURE) as usize as Value;
    match mode.as_str() {
        "hash" => _ = fai_hash_borrowed(function),
        "equal" => _ = fai_equal_borrowed(imm_int(0), function),
        "nested" => {
            let root = data(1, &[arr(&[imm_int(0)]), function]);
            _ = fai_equal_borrowed(root, root);
        }
        "suspended-equal" => {
            let plain = data(2, &[function]);
            let captured = data(2, &[function, imm_int(2)]);
            _ = fai_equal_borrowed(plain, captured);
        }
        "suspended-order" => {
            let first = data(2, &[function, imm_int(3), imm_int(4)]);
            let second = data(2, &[function, imm_int(2)]);
            _ = fai_compare_borrowed(first, second);
        }
        "order" => _ = fai_compare_borrowed(function, imm_int(0)),
        _ => panic!("unknown operation"),
    }
}

#[cfg(not(miri))]
#[track_caller]
fn check_function_error(mode: &str, operation: &str) {
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "hash_tests::polymorphic_key_worker", "--nocapture"])
        .env("FAI_FUNCTION_KEY_TEST", mode)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(71));
    let expected = format!("fai: {operation} is not defined on functions");
    assert!(String::from_utf8_lossy(&result.stderr).contains(&expected));
}

#[cfg(not(miri))]
#[test]
fn a_function_key_cannot_be_hashed() {
    check_function_error("hash", "hashing");
}

#[cfg(not(miri))]
#[test]
fn equality_checks_a_function_on_the_right_of_an_immediate() {
    check_function_error("equal", "equality/ordering");
}

#[cfg(not(miri))]
#[test]
fn equality_rejects_a_function_even_under_identical_roots() {
    check_function_error("nested", "equality/ordering");
}

#[cfg(not(miri))]
#[test]
fn ordering_rejects_a_function_before_reading_its_payload() {
    check_function_error("order", "equality/ordering");
}

#[cfg(not(miri))]
#[test]
fn comparing_a_plain_and_captured_suspension_reaches_the_function() {
    check_function_error("suspended-equal", "equality/ordering");
}

#[cfg(not(miri))]
#[test]
fn ordering_suspensions_cannot_observe_the_number_of_captures() {
    check_function_error("suspended-order", "equality/ordering");
}

#[test]
fn different_constructor_tags_skip_suspended_functions() {
    let _guard = lock();
    let before = live_count();
    let function = (&raw const FAI_INT_SUB_CLOSURE) as usize as Value;
    let a = data(0, &[function, imm_int(1)]);
    let b = data(1, &[function]);
    assert!(!values_equal(a, b));
    assert!(values_compare(a, b).is_lt());
    fai_drop(a);
    fai_drop(b);
    assert_eq!(live_count(), before);
}

#[test]
fn data_cells_hash_structurally() {
    let _g = lock();
    let base = live_count();
    // Two separately-built `Some 5`-shaped cells (tag 1, one field) hash equally.
    let a = data(1, &[imm_int(5)]);
    let b = data(1, &[imm_int(5)]);
    assert_eq!(fai_hash_borrowed(a), fai_hash_borrowed(b), "equal data cells hash equally");
    fai_drop(a);
    fai_drop(b);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn data_cell_field_order_is_significant() {
    let _g = lock();
    let base = live_count();
    // `Pair 1 2` and `Pair 2 1` are unequal, so they should hash differently.
    let a = data(0, &[imm_int(1), imm_int(2)]);
    let b = data(0, &[imm_int(2), imm_int(1)]);
    assert_ne!(fai_hash_borrowed(a), fai_hash_borrowed(b), "field order affects the hash");
    fai_drop(a);
    fai_drop(b);
    assert_eq!(live_count(), base, "leak-free");
}

#[track_caller]
fn distributed_pairs(keys: impl IntoIterator<Item = (i64, i64)>) {
    let _guard = lock();
    let baseline = live_count();
    let mut buckets = [0usize; 1024];
    let mut hashes = std::collections::HashSet::new();
    let mut count = 0;
    for (x, y) in keys {
        let pair = data(0, &[make_int(x), make_int(y)]);
        let hash = values_hash(pair);
        hashes.insert(hash);
        buckets[hash as usize & 1023] += 1;
        count += 1;
        fai_drop(pair);
    }
    assert_eq!(count, 4096);
    assert_eq!(hashes.len(), count, "structured pairs have distinct full hashes");
    assert!(buckets.iter().filter(|count| **count > 0).count() >= 970);
    assert!(*buckets.iter().max().unwrap() <= 24);
    assert_eq!(live_count(), baseline);
}

#[test]
fn grid_pair_keys_have_no_dense_bucket_clusters() {
    distributed_pairs((-32..32).flat_map(|x| (-32..32).map(move |y| (x, y))));
}

#[test]
fn equal_coordinate_keys_have_no_dense_bucket_clusters() {
    distributed_pairs((-2048..2048).map(|value| (value, value)));
}

#[test]
fn opposite_coordinate_keys_have_no_dense_bucket_clusters() {
    distributed_pairs((-2048..2048).map(|value| (value, -value)));
}

#[test]
fn raw_and_boxed_float_records_keep_identical_hashes() {
    let _guard = lock();
    let baseline = live_count();
    let fields =
        [0xfff8_0000_0000_1234u64 as i64, 0, 1.25f64.to_bits() as i64, (-0.0f64).to_bits() as i64];
    let descriptor = intern_data_descriptor(15);
    // SAFETY: all four fields are initialized raw Float slots.
    let raw = unsafe { fai_make_data_scalar(descriptor, 0, 4, fields.as_ptr()) };
    let boxed = data(0, &fields.map(|bits| fai_box_float(bits)));
    assert!(values_equal(raw, boxed));
    assert_eq!(values_hash(raw), values_hash(boxed));
    fai_drop(raw);
    fai_drop(boxed);
    assert_eq!(live_count(), baseline);
}

#[test]
fn immediate_pair_hash_keeps_its_exact_value() {
    let _guard = lock();
    let baseline = live_count();
    let pair = data(0, &[imm_int(-7), imm_int(42)]);
    assert_eq!(values_hash(pair), 0xe463_eab4_18b4_5b5a);
    fai_drop(pair);
    assert_eq!(live_count(), baseline);
}

#[test]
fn full_width_pair_hash_keeps_its_exact_value() {
    let _guard = lock();
    let baseline = live_count();
    let pair = data(0, &[make_int(i64::MIN), make_int(i64::MAX)]);
    assert_eq!(values_hash(pair), 0x809d_3de7_a19e_f370);
    fai_drop(pair);
    assert_eq!(live_count(), baseline);
}

#[test]
fn arrays_hash_structurally() {
    let _g = lock();
    let base = live_count();
    let a = arr(&[imm_int(1), imm_int(2), imm_int(3)]);
    let b = arr(&[imm_int(1), imm_int(2), imm_int(3)]);
    assert_eq!(fai_hash_borrowed(a), fai_hash_borrowed(b), "equal arrays hash equally");
    fai_drop(a);
    fai_drop(b);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn array_order_and_length_are_significant() {
    let _g = lock();
    let base = live_count();
    let a = arr(&[imm_int(1), imm_int(2), imm_int(3)]);
    let rev = arr(&[imm_int(3), imm_int(2), imm_int(1)]);
    let short = arr(&[imm_int(1), imm_int(2)]);
    assert_ne!(fai_hash_borrowed(a), fai_hash_borrowed(rev), "element order affects the hash");
    assert_ne!(fai_hash_borrowed(a), fai_hash_borrowed(short), "length affects the hash");
    fai_drop(a);
    fai_drop(rev);
    fai_drop(short);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn nested_data_hashes_equal() {
    let _g = lock();
    let base = live_count();
    // `Node (Some 5) [1, 2]` built twice hashes equally (recursion through both a
    // data field and an array field).
    let a = data(2, &[data(1, &[imm_int(5)]), arr(&[imm_int(1), imm_int(2)])]);
    let b = data(2, &[data(1, &[imm_int(5)]), arr(&[imm_int(1), imm_int(2)])]);
    assert_eq!(fai_hash_borrowed(a), fai_hash_borrowed(b));
    fai_drop(a);
    fai_drop(b);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn niche_none_hashes_like_standard_none() {
    // The niche `None` sentinel and the standard `None` (the immediate nullary
    // tag-0, which `imm_int(0)` also is) compare equal, so they must hash equally.
    let _g = lock();
    let base = live_count();
    assert_eq!(
        fai_hash_borrowed(fai_none_value()),
        fai_hash_borrowed(imm_int(0)),
        "the niche None sentinel hashes like the standard None"
    );
    assert_eq!(live_count(), base, "leak-free (immortal sentinel, immediate operand)");
}
