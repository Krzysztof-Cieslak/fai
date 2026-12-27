//! Property-based tests for the runtime invariants.
//!
//! All cases run under the global [`lock`] (the live-object counter and console
//! sink are process-global) and assert **reference-count balance** — the live
//! count returns to its starting value — alongside value correctness. The
//! `TestRunner` is driven manually so the lock is held across every case.
//!
//! The live-object counter is compiled in only under `debug_assertions`, so the
//! balance assertions hold only in a debug build (the default for `cargo test`).

use proptest::prelude::*;
use proptest::test_runner::{TestCaseError, TestRunner};

use super::*;
use crate::tests::lock;

/// Runs `body` over many generated `strategy` values with the runtime lock held.
fn check<S, F>(strategy: S, body: F)
where
    S: Strategy,
    F: Fn(S::Value) -> Result<(), TestCaseError>,
{
    let _guard = lock();
    TestRunner::default().run(&strategy, body).expect("property holds");
}

const TRUE: Value = 3;
const FALSE: Value = 1;

#[test]
fn prop_frame_decimal_matches_owned_formatting() {
    check((any::<i64>(), 0..=DECIMAL_LITERAL_BYTES, 0..=DECIMAL_LITERAL_BYTES), |(x, a, b)| {
        let before = (live_count(), live_bytes());
        let left = "a".repeat(a);
        let right = "β".repeat(b.min(DECIMAL_LITERAL_BYTES - a) / 2);
        let prefix = make_str(&left);
        let suffix = make_str(&right);
        let mut buffer = [0u64; DECIMAL_SLOT_BYTES / 8];
        let slot = buffer.as_mut_ptr().cast();
        // SAFETY: the word array supplies the complete aligned frame slot,
        // the input Strings stay live and the result never leaves this frame.
        unsafe { fai_format_int_in_slot(slot, prefix, x, suffix) };
        let value = from_obj(slot);
        let expected = make_str(&format!("{left}{x}{right}"));
        prop_assert!(values_equal(value, expected));
        prop_assert_eq!(values_hash(value), values_hash(expected));
        fai_drop(value);
        fai_drop(expected);
        fai_drop(prefix);
        fai_drop(suffix);
        prop_assert_eq!((live_count(), live_bytes()), before);
        Ok(())
    });
}

#[test]
fn prop_compact_register_entries_agree_with_uniform_construction() {
    check(
        (0u32..2048, prop::collection::vec(any::<i64>(), 1..=4), 0usize..=5),
        |(tag, words, old_width)| {
            let before = (live_count(), live_bytes());
            let n = words.len();
            let header = compact_data_metadata(tag, n, 0).unwrap() | 1;
            let originals: Vec<_> = words.into_iter().map(|word| fai_box_int(word)).collect();
            // SAFETY: each cell gets its own references. The generated compact
            // header matches the selected arity and all fields use uniform slots.
            let (expected, fresh, rebuilt) = unsafe {
                let expected = fai_make_data(i64::from(tag), n as i64, originals.as_ptr());
                let fresh = match *originals.as_slice() {
                    [a] => fai_make_compact1(header, fai_dup(a)),
                    [a, b] => fai_make_compact2(header, fai_dup(a), fai_dup(b)),
                    [a, b, c] => fai_make_compact3(header, fai_dup(a), fai_dup(b), fai_dup(c)),
                    [a, b, c, d] => {
                        fai_make_compact4(header, fai_dup(a), fai_dup(b), fai_dup(c), fai_dup(d))
                    }
                    _ => unreachable!(),
                };
                let token = if old_width == 0 {
                    NO_REUSE
                } else {
                    fai_drop_reuse(fai_make_data(0, old_width as i64, [FAI_UNIT; 5].as_ptr()))
                };
                let rebuilt = match *originals.as_slice() {
                    [a] => fai_reuse_compact1(token, header, fai_dup(a)),
                    [a, b] => fai_reuse_compact2(token, header, fai_dup(a), fai_dup(b)),
                    [a, b, c] => {
                        fai_reuse_compact3(token, header, fai_dup(a), fai_dup(b), fai_dup(c))
                    }
                    [a, b, c, d] => fai_reuse_compact4(
                        token,
                        header,
                        fai_dup(a),
                        fai_dup(b),
                        fai_dup(c),
                        fai_dup(d),
                    ),
                    _ => unreachable!(),
                };
                if n == old_width {
                    prop_assert_eq!(rebuilt, token);
                }
                (expected, fresh, rebuilt)
            };
            prop_assert!(values_equal(expected, fresh));
            prop_assert!(values_equal(expected, rebuilt));
            prop_assert_eq!(fai_hash_borrowed(expected), fai_hash_borrowed(rebuilt));
            fai_drop(expected);
            fai_drop(fresh);
            fai_drop(rebuilt);
            prop_assert_eq!((live_count(), live_bytes()), before);
            Ok(())
        },
    );
}

#[test]
fn prop_complete_field_transfers_preserve_full_width_words() {
    check(
        (
            prop::collection::vec(any::<i64>(), 1..=MAX_TRANSFER_FIELDS),
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
        ),
        |(inputs, shared, retain, reset)| {
            let before = (live_count(), live_bytes());
            let slots: Vec<_> = inputs.iter().map(|&n| fai_box_int(n)).collect();
            // SAFETY: these initialized uniform slots transfer into the new compact cell.
            let cell = unsafe { fai_make_data(0, slots.len() as i64, slots.as_ptr()) };
            if shared {
                fai_mark_shared(cell);
            }
            let alias = retain.then(|| fai_dup(cell));
            // SAFETY: slots still holds every field word in order. Ownership
            // moves back from the cell before reading or releasing any value.
            unsafe {
                if reset {
                    let token = fai_reset_fields(cell);
                    prop_assert_eq!(token != NO_REUSE, !retain);
                    fai_free_reuse(token);
                } else {
                    fai_take_fields(cell);
                }
            }
            for (i, slot) in slots.into_iter().enumerate() {
                prop_assert_eq!(unbox_int(slot), inputs[i]);
                fai_drop(slot);
                if let Some(alias) = alias {
                    let copy = fai_data_field(alias, i as i64);
                    prop_assert_eq!(read_int(copy), inputs[i]);
                    fai_drop(copy);
                }
            }
            if let Some(alias) = alias {
                fai_drop(alias);
            }
            prop_assert_eq!((live_count(), live_bytes()), before);
            Ok(())
        },
    );
}

#[test]
fn prop_transferred_pair_matches_ordinary_ownership() {
    check(
        (any::<i64>(), any::<i64>(), any::<bool>(), any::<bool>(), any::<bool>()),
        |(x, y, shared, retain, reset)| {
            let base = (live_count(), live_bytes());
            let fields = [fai_box_int(x), fai_box_int(y)];
            // SAFETY: two owned words are transferred into a compact uniform pair.
            let pair = unsafe { fai_make_data(0, 2, fields.as_ptr()) };
            if shared {
                fai_mark_shared(pair);
            }
            let snapshot = retain.then(|| fai_dup(pair));
            // SAFETY: `fields` holds both original slot words, still protected
            // by `pair`. Only after consumption do they own their references.
            unsafe {
                if reset {
                    let token = fai_reset_fields(pair);
                    prop_assert_eq!(token != NO_REUSE, !retain);
                    fai_free_reuse(token);
                } else {
                    fai_take_fields(pair);
                }
            }
            prop_assert_eq!((unbox_int(fields[0]), unbox_int(fields[1])), (x, y));
            fai_drop(fields[0]);
            fai_drop(fields[1]);
            if let Some(snapshot) = snapshot {
                let a = fai_data_field(snapshot, 0);
                let b = fai_data_field(snapshot, 1);
                prop_assert_eq!((unbox_int(a), unbox_int(b)), (x, y));
                fai_drop(a);
                fai_drop(b);
                fai_drop(snapshot);
            }
            prop_assert_eq!((live_count(), live_bytes()), base);
            Ok(())
        },
    );
}

unsafe extern "C" fn code_add(_env: *const i64, args: *const i64) -> Value {
    // SAFETY: two owned arguments; `fai_int_add` consumes both.
    unsafe { fai_int_add(*args, *args.add(1)) }
}

#[test]
fn prop_box_int_round_trips_and_tags_correctly() {
    check(any::<i64>(), |n| {
        let base = live_count();
        let v = fai_box_int(n);
        prop_assert_eq!(unbox_int(v), n);
        // Immediate exactly when the value fits 63 bits.
        prop_assert_eq!(is_boxed(v), !fits_immediate(n));
        fai_drop(v);
        prop_assert_eq!(live_count(), base);
        Ok(())
    });
}

#[test]
fn prop_arithmetic_matches_wrapping() {
    check((any::<i64>(), any::<i64>()), |(a, b)| {
        let base = live_count();
        let (xa, xb) = (fai_box_int(a), fai_box_int(b));
        for (got, expected) in [
            (fai_int_add(fai_dup(xa), fai_dup(xb)), a.wrapping_add(b)),
            (fai_int_sub(fai_dup(xa), fai_dup(xb)), a.wrapping_sub(b)),
            (fai_int_mul(fai_dup(xa), fai_dup(xb)), a.wrapping_mul(b)),
        ] {
            prop_assert_eq!(unbox_int(got), expected);
            fai_drop(got);
        }
        fai_drop(xa);
        fai_drop(xb);
        prop_assert_eq!(live_count(), base);
        Ok(())
    });
}

#[test]
fn prop_division_matches_wrapping() {
    let nonzero = (any::<i64>(), any::<i64>().prop_filter("nonzero divisor", |b| *b != 0));
    check(nonzero, |(a, b)| {
        let base = live_count();
        let div = fai_int_div(fai_box_int(a), fai_box_int(b));
        prop_assert_eq!(unbox_int(div), a.wrapping_div(b));
        fai_drop(div);
        let rem = fai_int_rem(fai_box_int(a), fai_box_int(b));
        prop_assert_eq!(unbox_int(rem), a.wrapping_rem(b));
        fai_drop(rem);
        prop_assert_eq!(live_count(), base);
        Ok(())
    });
}

#[test]
fn prop_comparisons_match() {
    check((any::<i64>(), any::<i64>()), |(a, b)| {
        let want = |c: bool| if c { TRUE } else { FALSE };
        prop_assert_eq!(fai_int_lt(fai_box_int(a), fai_box_int(b)), want(a < b));
        prop_assert_eq!(fai_int_le(fai_box_int(a), fai_box_int(b)), want(a <= b));
        prop_assert_eq!(fai_int_gt(fai_box_int(a), fai_box_int(b)), want(a > b));
        prop_assert_eq!(fai_int_ge(fai_box_int(a), fai_box_int(b)), want(a >= b));
        Ok(())
    });
}

#[test]
fn prop_equality_is_reflexive_and_correct_on_ints() {
    check((any::<i64>(), any::<i64>()), |(a, b)| {
        let base = live_count();
        prop_assert_eq!(fai_equal(fai_box_int(a), fai_box_int(a)), TRUE);
        let want = if a == b { TRUE } else { FALSE };
        prop_assert_eq!(fai_equal(fai_box_int(a), fai_box_int(b)), want);
        prop_assert_eq!(live_count(), base);
        Ok(())
    });
}

#[test]
fn prop_string_concat_preserves_bytes() {
    check(
        (
            proptest::collection::vec(any::<u8>(), 0..64),
            proptest::collection::vec(any::<u8>(), 0..64),
        ),
        |(a, b)| {
            let base = live_count();
            let sa = make_string(&a);
            let sb = make_string(&b);
            let cat = fai_string_concat(sa, sb);
            // SAFETY: `cat` is a live boxed string; copy out before dropping it.
            let got = unsafe { string_bytes(cat) }.to_vec();
            let mut expected = a.clone();
            expected.extend_from_slice(&b);
            prop_assert_eq!(got, expected);
            fai_drop(cat);
            prop_assert_eq!(live_count(), base);
            Ok(())
        },
    );
}

#[test]
fn prop_unique_concat_fold_matches_naive_and_never_copies() {
    // Building a string by folding `++` onto a uniquely-owned accumulator yields
    // the same bytes as a one-shot concatenation, and — because the accumulator is
    // never shared — does so without a single uniqueness-loss copy, whatever the
    // number and sizes of the pieces (the amortized in-place builder).
    let pieces = proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..16), 1..32);
    check(pieces, |pieces| {
        let base = live_count();
        reset_allocations();
        let mut acc = make_string(&pieces[0]);
        for piece in &pieces[1..] {
            acc = fai_string_concat(acc, make_string(piece));
        }
        // SAFETY: `acc` is a live boxed string; copy out before dropping it.
        let got = unsafe { string_bytes(acc) }.to_vec();
        let expected: Vec<u8> = pieces.concat();
        prop_assert_eq!(got, expected);
        prop_assert_eq!(string_copies(), 0, "a unique builder never forks");
        fai_drop(acc);
        prop_assert_eq!(live_count(), base);
        Ok(())
    });
}

#[test]
fn prop_take_matches_char_prefix_and_is_leak_free() {
    // `String.take n` over an arbitrary Unicode string yields the first `n`
    // characters (a view or a copy), landing on character boundaries, and the run
    // is reference-count balanced.
    let strat = (proptest::collection::vec(any::<char>(), 0..40), 0usize..50);
    check(strat, |(chars, n)| {
        let base = live_count();
        let text: String = chars.into_iter().collect();
        let s = make_string(text.as_bytes());
        let r = fai_string_take(imm_int(n as i64), s);
        // SAFETY: `r` is a live string-like value of valid UTF-8.
        let got = unsafe { string_str(r) }.to_owned();
        let expected: String = text.chars().take(n).collect();
        prop_assert_eq!(got, expected);
        fai_drop(r);
        prop_assert_eq!(live_count(), base);
        Ok(())
    });
}

#[test]
fn prop_drop_matches_char_suffix_and_is_leak_free() {
    // `String.drop n` yields all but the first `n` characters; a slice view shares
    // the base and equals the same suffix as an inline string.
    let strat = (proptest::collection::vec(any::<char>(), 0..40), 0usize..50);
    check(strat, |(chars, n)| {
        let base = live_count();
        let text: String = chars.into_iter().collect();
        let s = make_string(text.as_bytes());
        let r = fai_string_drop(imm_int(n as i64), s);
        // SAFETY: `r` is a live string-like value of valid UTF-8.
        let got = unsafe { string_str(r) }.to_owned();
        let expected: String = text.chars().skip(n).collect();
        prop_assert_eq!(got, expected);
        fai_drop(r);
        prop_assert_eq!(live_count(), base);
        Ok(())
    });
}

#[test]
fn prop_string_equality_matches_bytes() {
    let bytes = || proptest::collection::vec(any::<u8>(), 0..32);
    check((bytes(), bytes()), |(a, b)| {
        let base = live_count();
        let want = if a == b { TRUE } else { FALSE };
        prop_assert_eq!(fai_equal(make_string(&a), make_string(&b)), want);
        prop_assert_eq!(live_count(), base);
        Ok(())
    });
}

#[test]
fn prop_decimal_append_matches_string_concatenation() {
    check((".{0,32}", any::<i64>(), ".{0,32}"), |(left, n, right)| {
        let base = (live_count(), live_bytes());
        let text = fai_string_append_int(make_str(&left), make_int(n), make_str(&right));
        let expected = format!("{left}{n}{right}");
        prop_assert_eq!(read_string(text), expected.as_bytes());
        prop_assert_eq!(read_int(fai_string_length(text)), expected.chars().count() as i64);
        prop_assert_eq!((live_count(), live_bytes()), base);
        Ok(())
    });
}

#[test]
fn prop_apply_n_is_split_invariant() {
    // Applying a 2-ary closure as [a, b], or [a] then [b], yields the same sum
    // and leaves nothing live.
    check((any::<i64>(), any::<i64>(), 0u8..=2), |(a, b, split)| {
        let base = live_count();
        // SAFETY: a freshly built arity-2 closure; args are owned immediates/ints.
        let result = unsafe {
            let add = fai_make_closure(code_add as *const u8, 2, 0, std::ptr::null());
            match split {
                0 => {
                    let args = [fai_box_int(a), fai_box_int(b)];
                    fai_apply_n(add, 2, args.as_ptr())
                }
                _ => {
                    let first = [fai_box_int(a)];
                    let pap = fai_apply_n(add, 1, first.as_ptr());
                    let second = [fai_box_int(b)];
                    fai_apply_n(pap, 1, second.as_ptr())
                }
            }
        };
        prop_assert_eq!(unbox_int(result), a.wrapping_add(b));
        fai_drop(result);
        prop_assert_eq!(live_count(), base);
        Ok(())
    });
}

#[test]
fn prop_partial_prefixes_preserve_every_owned_slot_across_the_stack_limit() {
    check((any::<[i64; 8]>(), 0usize..8, 0usize..8), |(values, a, b)| {
        let base = (live_count(), live_bytes());
        let args = values.map(make_int);
        // SAFETY: the test entry consumes exactly eight owned values and
        // has no environment. Each split below transfers a disjoint prefix.
        let f = unsafe {
            fai_make_closure(crate::tests::collect_args::<8> as *const u8, 8, 0, std::ptr::null())
        };
        let first = apply(f, &args[..a.min(b)]);
        let second = apply(first, &args[a.min(b)..a.max(b)]);
        let result = apply(second, &args[a.max(b)..]);
        let expected = cons_list(&values.map(make_int));
        prop_assert_eq!(fai_equal(result, expected), TRUE);
        prop_assert_eq!((live_count(), live_bytes()), base);
        Ok(())
    });
}

#[test]
fn prop_borrowed_prefixes_have_independent_lifetimes_across_the_stack_limit() {
    check((any::<[i64; 8]>(), 0usize..8, 0usize..8, any::<bool>()), |(values, a, b, shared)| {
        let base = (live_count(), live_bytes());
        let args = values.map(make_int);
        let (lo, hi) = (a.min(b), a.max(b));
        // SAFETY: the entry consumes eight owned words. Each call transfers
        // a disjoint slice and the borrowed target stays alive through return.
        let result = unsafe {
            let f = fai_make_closure(
                crate::tests::collect_args::<8> as *const u8,
                8,
                0,
                std::ptr::null(),
            );
            let first = fai_apply_n_borrowed(f, lo as u64, args.as_ptr());
            fai_drop(f);
            if shared {
                fai_mark_shared(first);
            }
            let next = fai_apply_n_borrowed(first, (hi - lo) as u64, args[lo..].as_ptr());
            fai_drop(first);
            let result = fai_apply_n_borrowed(next, (8 - hi) as u64, args[hi..].as_ptr());
            fai_drop(next);
            result
        };
        prop_assert_eq!(fai_equal(result, cons_list(&values.map(make_int))), TRUE);
        prop_assert_eq!((live_count(), live_bytes()), base);
        Ok(())
    });
}

#[test]
fn prop_reference_counting_is_balanced() {
    // Build a boxed value, duplicate it `dups` times (so the count is dups + 1),
    // then drop it that many times: the object is freed exactly at zero.
    check(0usize..32, |dups| {
        let base = live_count();
        let value = fai_box_int(1 << 62); // boxed (heap) so it is actually counted
        prop_assert_eq!(live_count(), base + 1);
        for _ in 0..dups {
            fai_dup(value);
        }
        for _ in 0..dups {
            fai_drop(value);
        }
        prop_assert_eq!(live_count(), base + 1, "still one owner after balanced dup/drop");
        fai_drop(value);
        prop_assert_eq!(live_count(), base, "freed at the final drop");
        Ok(())
    });
}

#[test]
fn prop_dup_drop_on_immediates_never_allocates() {
    check(any::<i64>().prop_filter("immediate", |n| fits_immediate(*n)), |n| {
        let base = live_count();
        let v = imm_int(n);
        fai_dup(v);
        fai_drop(v);
        prop_assert_eq!(live_count(), base, "immediates are not heap objects");
        Ok(())
    });
}

#[test]
fn prop_allocator_invariants_hold_over_random_op_sequences() {
    // Each generated byte string is a sequence of alloc/free ops over sizes that
    // span the pooled classes and the large fallback. `run_ops` checks no-alias,
    // alignment, and payload integrity after every step (panicking, which proptest
    // shrinks); the balance assertion confirms nothing is left live.
    check(proptest::collection::vec(any::<u8>(), 0..512), |data| {
        let base = live_count();
        run_ops(&data);
        prop_assert_eq!(live_count(), base, "the op sequence freed everything");
        Ok(())
    });
}
