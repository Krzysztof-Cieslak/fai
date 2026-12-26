//! `String` runtime unit tests: the in-place amortized-append concatenation.
//!
//! These exercise [`fai_string_concat`] directly — the unique in-place append, the
//! unique-but-full grow, the shared fork, and the empty-operand fast paths — plus
//! aliasing, large (pool-bypassing) builds, and multibyte UTF-8. Every test holds
//! the global [`lock`] and asserts reference-count balance (the live count returns
//! to its start); the in-place/grow/shared tests additionally pin the allocation
//! counter and [`string_copies`] (the uniqueness-loss signal). Both counters are
//! compiled in only under `debug_assertions`, the default for `cargo test`.

use super::*;
use crate::tests::lock;

/// A string's live byte length.
fn len_of(s: Value) -> usize {
    // SAFETY: `s` is a boxed string.
    unsafe { read_u64(as_obj(s), STRING_LEN_OFFSET) as usize }
}

/// A string's inline byte capacity (live bytes plus spare).
fn cap_of(s: Value) -> usize {
    // SAFETY: `s` is a boxed string.
    unsafe { string_cap(s) }
}

/// A string's content as an owned `String` (the test holds the lock, so borrowing
/// the bytes for the copy is sound).
fn contents(s: Value) -> String {
    // SAFETY: `s` is a boxed `String` of valid UTF-8.
    unsafe { string_str(s) }.to_owned()
}

// ===========================================================================
// Unique left operand: append in place, growing (doubling) when full.
// ===========================================================================

#[test]
fn concat_appends_in_place_when_unique_with_spare() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    // A 3-byte string rounds up to 8 bytes of capacity, so it has spare room.
    let a = make_string(b"abc");
    assert!(cap_of(a) >= 5, "a tight short string has alignment slack to append into");
    let b = make_string(b"de");
    let before = allocations();
    let r = fai_string_concat(a, b);
    assert_eq!(allocations() - before, 0, "a unique in-place append allocates nothing");
    assert_eq!(string_copies(), 0, "a unique in-place append copies nothing");
    assert_eq!(r, a, "the result reuses the left buffer in place");
    assert_eq!(contents(r), "abcde");
    assert_eq!(len_of(r), 5);
    fai_drop(r);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn delimited_append_keeps_the_existing_prefix_and_borrows_the_pieces() {
    let _guard = lock();
    let base = live_count();
    let output = make_str("a");
    let before = make_str("[");
    let text = make_str("xyz");
    let after = make_str("]");
    let count = allocations();
    let result = fai_string_append_between(output, before, text, after);
    assert_eq!(result, output);
    assert_eq!(allocations(), count);
    assert_eq!(contents(result), "a[xyz]");
    assert_eq!(contents(before), "[");
    assert_eq!(contents(text), "xyz");
    assert_eq!(contents(after), "]");
    // SAFETY: the append returned a live String.
    assert!(unsafe { string_is_ascii(result) });
    fai_drop(result);
    fai_drop(before);
    fai_drop(text);
    fai_drop(after);
    assert_eq!(live_count(), base);
}

#[test]
fn delimited_append_grows_once_for_both_delimiters_and_the_text() {
    let _guard = lock();
    let base = live_count();
    let output = make_str("12345678");
    let before = make_str("«");
    let after = make_str("»");
    let text = make_str("123456789");
    let count = allocations();
    let result = fai_string_append_between(output, before, text, after);
    assert_eq!(allocations() - count, 1);
    assert_eq!(contents(result), "12345678«123456789»");
    assert_eq!(cap_of(result), 32);
    // SAFETY: the append returned a live String.
    assert!(!unsafe { string_is_ascii(result) });
    fai_drop(result);
    fai_drop(before);
    fai_drop(after);
    fai_drop(text);
    assert_eq!(live_count(), base);
}

#[test]
fn delimited_append_updates_the_ascii_fact_on_an_in_place_write() {
    let _guard = lock();
    let base = live_count();
    let output = make_str("a");
    let quote = make_str("\"");
    let text = make_str("🌿");
    let result = fai_string_append_between(output, quote, text, quote);
    assert_eq!(result, output);
    assert_eq!(contents(result), "a\"🌿\"");
    // SAFETY: the append returned a live String.
    assert!(!unsafe { string_is_ascii(result) });
    fai_drop(result);
    fai_drop(quote);
    fai_drop(text);
    assert_eq!(live_count(), base);
}

#[test]
fn the_borrowed_middle_can_alias_the_prefix() {
    let _guard = lock();
    let base = live_count();
    let word = make_str("ab");
    let fence = make_str("|");
    let result = fai_string_append_between(fai_dup(word), fence, word, fence);
    assert_ne!(result, word);
    assert_eq!(contents(result), "ab|ab|");
    assert_eq!(contents(word), "ab");
    fai_drop(word);
    fai_drop(fence);
    fai_drop(result);
    assert_eq!(live_count(), base);
}

#[test]
fn delimited_append_keeps_a_view_of_the_consumed_prefix() {
    let _guard = lock();
    let base = live_count();
    let source = "xy".repeat(64);
    let output = make_str(&source);
    let view = fai_string_substring(imm_int(1), imm_int(64), fai_dup(output));
    // SAFETY: the substring result is a live String.
    assert!(unsafe { is_string_slice(view) });
    let quote = make_str("'");
    let result = fai_string_append_between(output, quote, view, quote);
    assert_eq!(contents(view), &source[1..65]);
    assert_eq!(contents(result), format!("{source}'{}'", &source[1..65]));
    fai_drop(view);
    fai_drop(quote);
    fai_drop(result);
    assert_eq!(live_count(), base);
}

#[test]
fn delimited_append_accepts_a_shared_slice_prefix_and_an_empty_middle() {
    let _guard = lock();
    let base = live_count();
    let source = make_str(&"a".repeat(128));
    let view = fai_string_substring(imm_int(3), imm_int(49), source);
    fai_mark_shared(view);
    let before = make_str("open");
    let empty = make_str("");
    let after = make_str("]");
    let result = fai_string_append_between(fai_dup(view), before, empty, after);
    assert_eq!(contents(view), "a".repeat(49));
    assert_eq!(contents(result), format!("{}open]", "a".repeat(49)));
    fai_drop(view);
    fai_drop(before);
    fai_drop(empty);
    fai_drop(after);
    fai_drop(result);
    assert_eq!(live_count(), base);
}

#[test]
fn concat_grows_with_doubled_capacity_when_unique_but_full() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    // An 8-byte string fills its 8-byte capacity exactly: the next append must grow.
    let a = make_string(b"abcdefgh");
    assert_eq!(len_of(a), 8);
    assert_eq!(cap_of(a), 8, "a multiple-of-8 string is full (no slack)");
    let b = make_string(b"xy");
    let before = allocations();
    let r = fai_string_concat(a, b);
    assert_eq!(allocations() - before, 1, "a full unique buffer grows into one new buffer");
    assert_eq!(
        string_copies(),
        0,
        "amortized growth of a unique buffer is not a uniqueness-loss copy"
    );
    assert_ne!(r, a, "growth moves to a fresh buffer");
    assert_eq!(contents(r), "abcdefghxy");
    assert_eq!(cap_of(r), 16, "capacity doubled so further appends amortize");
    fai_drop(r);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn growth_keeps_spare_bytes_below_the_mapping_threshold() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes(), allocation_stats::current());
    let left = "å".repeat(4096);
    let result = fai_string_concat(make_str(&left), make_str("中"));
    assert_eq!(contents(result), left + "中");
    assert_eq!(cap_of(result), large_pages::THRESHOLD - ALIGN - STRING_BYTES_OFFSET);
    assert_eq!(allocation_stats::current().mapped_bytes, baseline.2.mapped_bytes);
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), (baseline.0, baseline.1));
    assert_eq!(allocation_stats::current().system_bytes, baseline.2.system_bytes);
}

#[test]
fn a_decimal_append_can_use_the_last_unmapped_byte() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes(), allocation_stats::current());
    let capacity = large_pages::THRESHOLD - ALIGN - STRING_BYTES_OFFSET;
    let left = "a".repeat(8192);
    let tail = "b".repeat(capacity - left.len() - 20);
    let value = fai_string_append_int_raw(make_str(&left), i64::MIN, make_str(&tail));
    assert_eq!(cap_of(value), capacity);
    assert_eq!(contents(value), format!("{left}{}{tail}", i64::MIN));
    assert_eq!(allocation_stats::current().mapped_bytes, baseline.2.mapped_bytes);
    let grown = fai_string_concat(value, make_str("!"));
    assert_eq!(len_of(grown), capacity + 1);
    assert_eq!(cap_of(grown), 2 * large_pages::THRESHOLD);
    assert!(allocation_stats::current().mapped_bytes > baseline.2.mapped_bytes);
    assert_eq!(contents(grown), format!("{left}{}{tail}!", i64::MIN));
    fai_drop(grown);
    assert_eq!((live_count(), live_bytes()), (baseline.0, baseline.1));
    assert_eq!(allocation_stats::current().mapped_bytes, baseline.2.mapped_bytes);
}

#[test]
fn growth_that_requires_a_mapping_keeps_its_full_capacity() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes(), allocation_stats::current());
    let half = "x".repeat(large_pages::THRESHOLD / 2);
    let result = fai_string_concat(make_str(&half), make_str(&half));
    assert_eq!(cap_of(result), large_pages::THRESHOLD);
    assert_eq!(contents(result), half.repeat(2));
    assert!(allocation_stats::current().mapped_bytes > baseline.2.mapped_bytes);
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), (baseline.0, baseline.1));
    assert_eq!(allocation_stats::current().mapped_bytes, baseline.2.mapped_bytes);
}

// ===========================================================================
// Shared left operand: fork a fresh tight buffer, original unchanged.
// ===========================================================================

#[test]
fn concat_reuses_a_fitting_right_when_left_is_shared() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    let a = make_string(b"abc");
    fai_dup(a); // a second owner: the left operand is now shared (rc == 2).
    let b = make_string(b"de");
    let before = allocations();
    let r = fai_string_concat(a, b);
    assert_eq!(allocations() - before, 0, "the unique right buffer has enough spare capacity");
    assert_eq!(string_copies(), 0);
    assert_eq!(r, b, "the right buffer is reused for the prefix");
    assert_ne!(r, a, "the shared operand is not mutated");
    assert_eq!(contents(r), "abcde");
    assert_eq!(contents(a), "abc", "the shared left operand is left intact");
    fai_drop(a); // release the surviving owner
    fai_drop(r);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn concat_forks_when_both_operands_are_shared() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let left = make_string(b"abc");
    let right = make_string(b"de");
    reset_allocations();
    let result = fai_string_concat(fai_dup(left), fai_dup(right));
    assert_eq!(allocations(), 1);
    assert_eq!(contents(result), "abcde");
    assert_eq!(contents(left), "abc");
    assert_eq!(contents(right), "de");
    fai_drop(left);
    fai_drop(right);
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn concat_prepends_multibyte_text_without_allocation() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let left = make_str("🙂é");
    let retained = fai_dup(left);
    let right = make_str("ab");
    reset_allocations();
    let result = fai_string_concat(left, right);
    assert_eq!(result, right);
    assert_eq!(allocations(), 0);
    assert_eq!(contents(result), "🙂éab");
    assert_eq!(contents(retained), "🙂é");
    fai_drop(retained);
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn concat_reuses_the_right_buffer_at_exact_capacity() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let right = fai_string_concat(make_string(b"abcdefgh"), make_string(b"i"));
    let prefix = "x".repeat(cap_of(right) - len_of(right));
    let left = make_string(prefix.as_bytes());
    reset_allocations();
    let result = fai_string_concat(left, right);
    assert_eq!(result, right);
    assert_eq!(allocations(), 0);
    assert_eq!(len_of(result), cap_of(result));
    assert_eq!(contents(result), format!("{prefix}abcdefghi"));
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn concat_does_not_overrun_the_right_buffer() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let right = fai_string_concat(make_string(b"abcdefgh"), make_string(b"i"));
    let prefix = "x".repeat(cap_of(right) - len_of(right) + 1);
    let left = make_string(prefix.as_bytes());
    reset_allocations();
    let result = fai_string_concat(left, right);
    assert_ne!(result, right);
    assert_eq!(allocations(), 1);
    assert_eq!(contents(result), format!("{prefix}abcdefghi"));
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn concat_never_prepends_a_slice_into_its_own_base() {
    let _guard = lock();
    let baseline = (live_count(), live_bytes());
    let right = fai_string_concat(make_string(&[b'a'; 64]), make_string(b"b"));
    let left = fai_string_take(imm_int(32), fai_dup(right));
    assert!(is_view(left));
    assert!(cap_of(right) >= len_of(left) + len_of(right));
    reset_allocations();
    let result = fai_string_concat(left, right);
    assert_ne!(result, right);
    assert_eq!(allocations(), 1);
    assert_eq!(contents(result), format!("{}b", "a".repeat(96)));
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), baseline);
}

#[test]
fn concat_of_an_aliased_string_takes_the_shared_path() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    let s = make_string(b"xy");
    fai_dup(s); // pass the same object as both operands (rc == 2), as codegen would.
    let r = fai_string_concat(s, s);
    assert_eq!(contents(r), "xyxy");
    assert_eq!(string_copies(), 1, "an aliased (shared) left operand forks rather than mutating");
    fai_drop(r);
    assert_eq!(live_count(), base, "leak-free (both passed references consumed)");
}

// ===========================================================================
// Empty-operand fast paths: the result is the other operand, no allocation.
// ===========================================================================

#[test]
fn concat_with_empty_right_returns_the_left_operand() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    let a = make_string(b"abc");
    let empty = make_string(b"");
    let before = allocations();
    let r = fai_string_concat(a, empty);
    assert_eq!(allocations() - before, 0, "concatenating the empty string allocates nothing");
    assert_eq!(string_copies(), 0);
    assert_eq!(r, a, "the result is the left operand");
    assert_eq!(contents(r), "abc");
    fai_drop(r);
    assert_eq!(live_count(), base, "leak-free (the empty operand was released)");
}

#[test]
fn concat_with_empty_left_returns_the_right_operand() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    let empty = make_string(b"");
    let a = make_string(b"abc");
    let before = allocations();
    let r = fai_string_concat(empty, a);
    assert_eq!(allocations() - before, 0, "concatenating onto the empty string allocates nothing");
    assert_eq!(r, a, "the result is the right operand");
    assert_eq!(contents(r), "abc");
    fai_drop(r);
    assert_eq!(live_count(), base, "leak-free (the empty operand was released)");
}

// ===========================================================================
// Large (pool-bypassing) unique build, and multibyte UTF-8.
// ===========================================================================

#[test]
fn unique_build_past_the_pool_size_never_loses_uniqueness() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    // Build well past MAX_POOLED_SIZE (512 B) by repeated append onto a unique
    // accumulator: every step is an in-place append or an amortized grow, so the
    // build never forks (zero uniqueness-loss copies) however large it gets.
    let mut s = make_string(b"start");
    for _ in 0..200 {
        s = fai_string_concat(s, make_string(b"0123456789"));
    }
    assert_eq!(len_of(s), 5 + 200 * 10);
    assert!(contents(s).starts_with("start0123456789"));
    assert!(contents(s).ends_with("0123456789"));
    assert_eq!(
        string_copies(),
        0,
        "a unique builder never loses uniqueness, even past the pool size"
    );
    fai_drop(s);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn concat_preserves_multibyte_utf8() {
    let _g = lock();
    let base = live_count();
    let a = make_string("héllo".as_bytes());
    let b = make_string("→世界".as_bytes());
    let r = fai_string_concat(a, b);
    assert_eq!(contents(r), "héllo→世界");
    fai_drop(r);
    assert_eq!(live_count(), base, "leak-free");
}

// ===========================================================================
// Borrowing slice views: take/drop/substring/split share the base buffer for a
// large piece (a view) and copy a small one. `string_views()` counts the views.
// ===========================================================================

/// Whether `v` is a borrowing slice view rather than an inline string.
fn is_view(v: Value) -> bool {
    // SAFETY: `v` is a boxed string-like value.
    unsafe { is_string_slice(v) }
}

/// A heap string of `n` ASCII `'a'` bytes.
fn ascii(n: usize) -> Value {
    make_string(&vec![b'a'; n])
}

#[test]
fn take_large_prefix_is_a_view() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    let s = make_string(b"0123456789abcdefghijklmnopqrstuvwxyz0123456789"); // 46 bytes
    let r = fai_string_take(imm_int(40), s); // 40 >= 32 and 40*4 >= 46 -> view
    assert!(is_view(r), "a large prefix is a borrowing view");
    assert_eq!(string_views(), 1);
    assert_eq!(contents(r), "0123456789abcdefghijklmnopqrstuvwxyz0123");
    fai_drop(r);
    assert_eq!(live_count(), base, "leak-free (the view released its base)");
}

#[test]
fn take_small_prefix_is_a_copy() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    let s = ascii(200);
    let r = fai_string_take(imm_int(10), s); // 10 < 32 -> copy
    assert!(!is_view(r), "a small prefix is copied, not viewed");
    assert_eq!(string_views(), 0);
    assert_eq!(contents(r).len(), 10);
    fai_drop(r);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn drop_keeps_a_large_suffix_as_a_view() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    let s = ascii(200);
    let r = fai_string_drop(imm_int(10), s); // keeps a 190-byte suffix -> view
    assert!(is_view(r));
    assert_eq!(string_views(), 1);
    assert_eq!(contents(r).len(), 190);
    fai_drop(r);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn substring_large_is_a_view_small_is_a_copy() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    let s = ascii(200);
    let big = fai_string_substring(imm_int(50), imm_int(100), fai_dup(s)); // 100 bytes -> view
    assert!(is_view(big));
    let small = fai_string_substring(imm_int(50), imm_int(8), s); // 8 bytes -> copy
    assert!(!is_view(small));
    assert_eq!(string_views(), 1);
    assert_eq!(contents(big).len(), 100);
    assert_eq!(contents(small).len(), 8);
    fai_drop(big);
    fai_drop(small);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn whole_string_slices_return_the_operand_uncopied() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    let s = ascii(100);
    let r = fai_string_take(imm_int(100), s); // n >= length -> the whole string
    assert_eq!(r, s, "taking the whole string hands the operand back");
    assert_eq!(string_views(), 0, "no view or copy for the whole-string case");
    let r2 = fai_string_drop(imm_int(0), r); // drop nothing -> the whole string
    assert_eq!(r2, s);
    fai_drop(r2);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn a_slice_view_equals_an_inline_string() {
    let _g = lock();
    let base = live_count();
    let s = make_string(b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJ"); // 36 bytes
    let view = fai_string_take(imm_int(34), s); // 34 >= 32 and 34*4 >= 36 -> view
    assert!(is_view(view));
    let same = make_string(b"abcdefghijklmnopqrstuvwxyzABCDEFGH"); // the view's 34 bytes
    assert_eq!(
        fai_equal(fai_dup(view), fai_dup(same)),
        from_bool(true),
        "view == inline by content"
    );
    assert_eq!(fai_compare_borrowed(view, same), imm_int(0), "view and inline order equal");
    let other = make_string(b"abcdefghijklmnopqrstuvwxyzABCDEFGX"); // differs in the last byte
    assert_eq!(fai_equal(fai_dup(view), other), from_bool(false));
    fai_drop(view);
    fai_drop(same);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn slice_of_a_slice_flattens_to_the_inline_base() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    let s = ascii(200);
    let v1 = fai_string_drop(imm_int(10), s); // view [10..200)
    assert!(is_view(v1));
    let v2 = fai_string_take(imm_int(100), v1); // a view of a view -> still a view
    assert!(is_view(v2));
    assert_eq!(string_views(), 2);
    assert_eq!(contents(v2), "a".repeat(100), "the slice-of-a-slice reads the right window");
    fai_drop(v2);
    assert_eq!(live_count(), base, "leak-free (v1's base ref transferred through v2)");
}

#[test]
fn concat_with_a_slice_left_operand_forks_to_inline() {
    let _g = lock();
    let base = live_count();
    let s = ascii(100);
    let view = fai_string_take(imm_int(50), s); // consumes s; view holds the base
    assert!(is_view(view));
    let r = fai_string_concat(view, make_string(b"XYZ")); // a slice owns no buffer -> fork
    assert!(!is_view(r), "a concatenation always yields a fresh inline string");
    assert_eq!(contents(r).len(), 53);
    assert!(contents(r).ends_with("XYZ"));
    fai_drop(r);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn concat_reads_a_slice_right_operand() {
    let _g = lock();
    let base = live_count();
    let s = ascii(100);
    let view = fai_string_take(imm_int(50), s);
    let r = fai_string_concat(make_string(b"XYZ"), view); // inline left, slice right
    assert_eq!(contents(r).len(), 53);
    assert!(contents(r).starts_with("XYZ"));
    fai_drop(r);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn split_into_few_large_pieces_yields_views() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    // Two 70-byte sections: each piece is >= 32 bytes and >= 1/4 of the 141-byte
    // base, so both are views.
    let section = "a".repeat(70);
    let src = make_string(format!("{section}|{section}").as_bytes());
    let list = fai_string_split(make_string(b"|"), src);
    assert_eq!(string_views(), 2, "both large pieces are views sharing the base");
    fai_drop(list);
    assert_eq!(live_count(), base, "leak-free (each view released the shared base)");
}

#[test]
fn split_into_many_small_pieces_copies() {
    let _g = lock();
    let base = live_count();
    reset_allocations();
    let src = make_string(b"a,b,c,d,e,f,g"); // seven 1-byte pieces
    let list = fai_string_split(make_string(b","), src);
    assert_eq!(string_views(), 0, "tiny pieces fall below the threshold and are copied");
    fai_drop(list);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn take_and_drop_land_on_char_boundaries() {
    let _g = lock();
    let base = live_count();
    let s = make_string("héllo→世界".as_bytes());
    let t = fai_string_take(imm_int(3), fai_dup(s)); // "hél" (1+2+1 bytes)
    assert_eq!(contents(t), "hél");
    let d = fai_string_drop(imm_int(5), s); // drop "héllo", keep "→世界"
    assert_eq!(contents(d), "→世界");
    fai_drop(t);
    fai_drop(d);
    assert_eq!(live_count(), base, "leak-free");
}

#[test]
fn character_offset_in_an_ascii_prefix_precedes_unicode() {
    assert_eq!(char_byte_offset("hello🙂", 5), 5);
}

#[test]
fn character_offset_after_unicode_counts_scalars() {
    assert_eq!(char_byte_offset("🙂hello", 3), 6);
}

#[test]
fn character_offset_inside_a_multibyte_prefix_stays_on_a_boundary() {
    assert_eq!(char_byte_offset("λ🙂x", 3), 7);
}

#[test]
fn character_offset_counts_embedded_nuls() {
    assert_eq!(char_byte_offset("a\0bc", 3), 3);
}

#[test]
fn character_offset_clamps_a_full_width_positive_index() {
    assert_eq!(char_byte_offset("λ🙂x", i64::MAX), 7);
}

#[test]
fn character_offset_clamps_a_full_width_negative_index() {
    assert_eq!(char_byte_offset("λ🙂x", i64::MIN), 0);
}

#[test]
fn character_offset_of_an_empty_string_is_zero() {
    assert_eq!(char_byte_offset("", 4), 0);
}

mod proptests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]
        #[test]
        fn character_offsets_match_unicode_scalar_prefixes(chars in prop::collection::vec(prop_oneof![Just('a'), Just('\0'), any::<char>()], 0..256), index in prop_oneof![-8i64..512, any::<i64>()]) {
            let text: String = chars.iter().collect();
            let count = usize::try_from(index.max(0)).unwrap_or(usize::MAX);
            let expected: usize = chars.iter().take(count).map(|c| c.len_utf8()).sum();
            prop_assert_eq!(char_byte_offset(&text, index), expected);
        }
    }
}
