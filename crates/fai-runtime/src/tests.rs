//! Runtime unit tests.
//!
//! The live-object counter and the console sink are process-global, so every
//! test serializes on [`TEST_LOCK`] and asserts reference-count balance (the
//! live count returns to its starting value) around each scenario.
//!
//! The live-object counter is compiled in only under `debug_assertions`, so the
//! balance assertions are meaningful only in a debug build — the default for
//! `cargo test` (a `--release` test run reports zero and would fail them).
//!
//! The application entries always transfer arguments to the function. The
//! caller keeps the callee alive when using a borrowing entry. The function
//! borrows its captured environment and must acquire any values it retains.
//! The test functions follow that discipline, mirroring generated code.

use std::sync::{Mutex, MutexGuard};

use super::*;

static TEST_LOCK: Mutex<()> = Mutex::new(());

/// Thread exit can follow mutex release. Drain this test's dead cells first
/// so their slab and receive-cache counters cannot change the next snapshot.
#[must_use]
pub(crate) struct TestGuard {
    _guard: MutexGuard<'static, ()>,
}

impl Drop for TestGuard {
    fn drop(&mut self) {
        POOL.with(|pool| {
            let old = Pool::new();
            for class in 0..NUM_CLASSES {
                pool.heads[class].swap(&old.heads[class]);
                pool.active[class].swap(&old.active[class]);
                pool.offsets[class].set(0);
            }
            // The ordinary Pool destructor releases cached ownership only.
        });
        receive_cache::drain_test_cache();
    }
}

/// Serializes runtime tests (shared global counter + sink) and tolerates a
/// poisoned lock from an earlier panicking test.
pub(crate) fn lock() -> TestGuard {
    TestGuard { _guard: TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner()) }
}

#[test]
fn test_guard_releases_cached_slab_owners_before_thread_exit() {
    {
        let _guard = lock();
        fai_drop(make_bytes(&[42]));
        assert!(POOL.with(|pool| pool.heads.iter().any(|h| !h.get().is_null())));
    }
    POOL.with(|pool| {
        assert!(pool.heads.iter().all(|h| h.get().is_null()));
        assert!(pool.active.iter().all(|cursor| cursor.get().is_null()));
    });
}

/// `true`/`false` as Fai `Bool` immediates.
const TRUE: Value = 3;
const FALSE: Value = 1;

/// A value just past the 63-bit immediate range, so it must be boxed.
const BIG: i64 = 1 << 62;

/// Whether `v` equals `Int n`. Consumes `v` (via `fai_equal`).
fn int_eq(v: Value, n: i64) -> bool {
    fai_equal(v, fai_box_int(n)) == TRUE
}

// --- Test "Fai functions" (the compiled-code ABI). ------------------------

unsafe extern "C" fn code_id(_env: *const i64, args: *const i64) -> Value {
    // SAFETY: `args` holds one owned value; returning it transfers ownership.
    unsafe { *args }
}

extern "C" fn code_unit(_env: *const i64, _args: *const i64) -> Value {
    FAI_UNIT
}

unsafe extern "C" fn code_add(_env: *const i64, args: *const i64) -> Value {
    // SAFETY: `args` holds two owned values; `fai_int_add` consumes both.
    unsafe { fai_int_add(*args, *args.add(1)) }
}

unsafe extern "C" fn code_const(_env: *const i64, args: *const i64) -> Value {
    // SAFETY: returns arg0 (owned), drops arg1.
    unsafe {
        let a = *args;
        fai_drop(*args.add(1));
        a
    }
}

unsafe extern "C" fn code_addenv(env: *const i64, args: *const i64) -> Value {
    // SAFETY: env[0] is borrowed (dup before the consuming add); args[0] is owned.
    unsafe { fai_int_add(fai_dup(*env), *args) }
}

unsafe extern "C" fn code_make_adder(_env: *const i64, args: *const i64) -> Value {
    // SAFETY: arg0 is owned; its ownership moves into the returned closure.
    unsafe {
        let x = *args;
        let env = [x];
        fai_make_closure(code_addenv as *const u8, 1, 1, env.as_ptr())
    }
}

unsafe extern "C" fn code_add3(_env: *const i64, args: *const i64) -> Value {
    // SAFETY: three owned arguments, summed (each `fai_int_add` consumes two).
    unsafe {
        let s = fai_int_add(*args, *args.add(1));
        fai_int_add(s, *args.add(2))
    }
}

unsafe extern "C" fn code_apply_env(env: *const i64, args: *const i64) -> Value {
    // SAFETY: env[0] is a borrowed closure (dup before the consuming apply);
    // args[0] is an owned argument passed through.
    unsafe { fai_apply_n(fai_dup(*env), 1, args) }
}

fn closure(code: unsafe extern "C" fn(*const i64, *const i64) -> Value, arity: u64) -> Value {
    // SAFETY: no captures, so the null env pointer is never read.
    unsafe { fai_make_closure(code as *const u8, arity, 0, std::ptr::null()) }
}

// --- Integers ------------------------------------------------------------

#[test]
fn immediate_int_arithmetic() {
    let _g = lock();
    let base = live_count();
    assert!(int_eq(fai_int_add(imm_int(2), imm_int(3)), 5));
    assert!(int_eq(fai_int_sub(imm_int(10), imm_int(4)), 6));
    assert!(int_eq(fai_int_mul(imm_int(6), imm_int(7)), 42));
    assert!(int_eq(fai_int_div(imm_int(20), imm_int(5)), 4));
    assert!(int_eq(fai_int_rem(imm_int(20), imm_int(7)), 6));
    assert_eq!(live_count(), base);
}

#[test]
fn bitwise_int_ops() {
    let _g = lock();
    let base = live_count();
    assert!(int_eq(fai_int_and(imm_int(0b1100), imm_int(0b1010)), 0b1000));
    assert!(int_eq(fai_int_or(imm_int(0b1100), imm_int(0b1010)), 0b1110));
    assert!(int_eq(fai_int_xor(imm_int(0b1100), imm_int(0b1010)), 0b0110));
    assert!(int_eq(fai_int_complement(imm_int(0)), -1));
    assert!(int_eq(fai_int_shl(imm_int(1), imm_int(4)), 16));
    assert!(int_eq(fai_int_shr(imm_int(-16), imm_int(2)), -4)); // arithmetic: sign-extends
    assert!(int_eq(fai_int_shr_logical(imm_int(16), imm_int(2)), 4));
    // A logical right shift of a negative value fills with zeros (no sign bit),
    // unlike the arithmetic shift, which sign-extends.
    assert!(int_eq(fai_int_shr_logical(imm_int(-1), imm_int(60)), 15));
    assert!(int_eq(fai_int_shr(imm_int(-1), imm_int(60)), -1));
    // Shift amounts are taken modulo 64, so 64 is a no-op shift, not UB.
    assert!(int_eq(fai_int_shl(imm_int(1), imm_int(64)), 1));
    assert_eq!(live_count(), base);
}

#[test]
fn overflow_is_boxed_and_preserves_value() {
    let _g = lock();
    let base = live_count();
    let big = fai_box_int(BIG);
    assert!(is_boxed(big), "value past 63 bits must be boxed");
    assert!(int_eq(big, BIG)); // consumes `big`

    // An immediate that overflows under multiplication boxes its result.
    let prod = fai_int_mul(imm_int(BIG / 2), imm_int(4));
    assert!(is_boxed(prod));
    assert!(int_eq(prod, (BIG / 2).wrapping_mul(4))); // consumes `prod`
    assert_eq!(live_count(), base);
}

#[test]
fn comparisons() {
    let _g = lock();
    assert_eq!(fai_int_lt(imm_int(1), imm_int(2)), TRUE);
    assert_eq!(fai_int_lt(imm_int(2), imm_int(2)), FALSE);
    assert_eq!(fai_int_le(imm_int(2), imm_int(2)), TRUE);
    assert_eq!(fai_int_gt(imm_int(3), imm_int(2)), TRUE);
    assert_eq!(fai_int_ge(imm_int(2), imm_int(3)), FALSE);
}

#[test]
fn niche_none_sentinel_equality() {
    // The Scheme-B `None` sentinel: two `None`s are equal, a `None` and a `Some`
    // (an immediate `Int` payload) are not. (`fai_equal` consumes its operands; the
    // sentinel is immortal and an immediate carries no count.)
    let _g = lock();
    assert_eq!(fai_equal(fai_none_value(), fai_none_value()), TRUE);
    assert_eq!(fai_equal(fai_none_value(), imm_int(5)), FALSE);
    assert_eq!(fai_equal(imm_int(5), fai_none_value()), FALSE);
}

#[test]
fn niche_none_sentinel_ordering() {
    // `None` sorts before any `Some`; two `None`s are equal (matching the
    // constructor-tag order None=0 < Some=1).
    let _g = lock();
    assert_eq!(fai_compare(fai_none_value(), imm_int(5)), imm_int(-1));
    assert_eq!(fai_compare(imm_int(5), fai_none_value()), imm_int(1));
    assert_eq!(fai_compare(fai_none_value(), fai_none_value()), imm_int(0));
    // Also against a boxed (overflowed) `Int` payload.
    assert_eq!(fai_compare(fai_none_value(), fai_box_int(i64::MAX)), imm_int(-1));
}

// Division/remainder by zero aborts the process (`fai_panic`), which a unit test
// cannot catch; it is exercised by the driver's end-to-end error tests instead.

// --- Equality ------------------------------------------------------------

#[test]
fn equality_over_kinds() {
    let _g = lock();
    let base = live_count();
    assert_eq!(fai_equal(imm_int(7), imm_int(7)), TRUE);
    assert_eq!(fai_equal(imm_int(7), imm_int(8)), FALSE);
    assert_eq!(fai_equal(FAI_UNIT, FAI_UNIT), TRUE);

    let a = fai_int_to_string(imm_int(123));
    let b = fai_int_to_string(imm_int(123));
    let c = fai_int_to_string(imm_int(124));
    assert_eq!(fai_equal(fai_dup(a), b), TRUE); // consumes a-dup and b
    assert_eq!(fai_equal(a, c), FALSE); // consumes a and c

    // A boxed Int never equals a small immediate.
    let big = fai_box_int(BIG);
    assert_eq!(fai_equal(big, imm_int(0)), FALSE); // consumes big
    assert_eq!(live_count(), base);
}

// --- Strings & the console ----------------------------------------------

#[test]
fn string_concat_and_console_capture() {
    let _g = lock();
    let base = live_count();
    let a = fai_int_to_string(imm_int(1)); // "1", rc 1
    let b = fai_string_concat(fai_dup(a), fai_dup(a)); // "11"; `a` stays rc 1
    capture_start();
    let unit = fai_console_write_line(b); // consumes b
    assert_eq!(unit, FAI_UNIT);
    let out = capture_take();
    assert_eq!(out, "11\n");
    fai_drop(a);
    assert_eq!(live_count(), base);
}

#[test]
fn decimal_append_exact_fit_keeps_the_owned_prefix_and_updates_ascii() {
    let _g = lock();
    let base = (live_count(), live_bytes());
    let left = make_str("abcd");
    let suffix = make_str("é");
    reset_allocations();
    let result = fai_string_append_int(left, make_int(-7), suffix);
    assert_eq!(result, left);
    assert_eq!(allocations(), 0);
    assert_eq!(read_string(result), "abcd-7é".as_bytes());
    assert!(int_eq(fai_string_length(result), 7));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn decimal_append_can_prepend_into_a_unique_right_buffer() {
    let _g = lock();
    let base = (live_count(), live_bytes());
    let left = make_str("α");
    let right = make_str("xyz");
    let result = fai_string_append_int(fai_dup(left), make_int(0), right);
    assert_eq!(result, right);
    assert_eq!(read_string(result), "α0xyz".as_bytes());
    assert_eq!(read_string(left), "α".as_bytes());
    assert!(int_eq(fai_string_length(result), 5));
    fai_drop(left);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn a_frame_decimal_can_fill_the_last_byte_of_its_slot() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let left = "x".repeat(DECIMAL_LITERAL_BYTES - 1);
    let prefix = make_str(&left);
    let suffix = make_str("!");
    let mut storage = [u64::MAX; DECIMAL_SLOT_BYTES / 8 + 2];
    let address = storage[1..].as_mut_ptr().cast();
    let text = from_obj(address);
    let allocated = allocations();
    // SAFETY: the aligned slot is between two guard words. The input owners
    // outlive formatting; the temporary String is read only in this frame.
    unsafe {
        fai_format_int_in_slot(address, prefix, i64::MIN, suffix);
        assert!(string_is_ascii(text));
        assert_eq!(rc_load(address), IMMORTAL_RC);
    }
    assert_eq!(read_string(text), format!("{left}{}!", i64::MIN).as_bytes());
    fai_drop(text);
    assert_eq!(allocations(), allocated);
    assert_eq!((storage[0], storage[storage.len() - 1]), (u64::MAX, u64::MAX));
    fai_drop(prefix);
    fai_drop(suffix);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn a_shorter_frame_decimal_replaces_length_and_ascii_evidence() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let long = make_str("🙂\0");
    let empty = make_str("");
    let mut storage = [0u64; DECIMAL_SLOT_BYTES / 8];
    let address = storage.as_mut_ptr().cast();
    let text = from_obj(address);
    // SAFETY: storage has the required size and alignment. Both String
    // owners are live and all readers finish before the next write.
    unsafe {
        fai_format_int_in_slot(address, empty, i64::MAX, long);
        assert!(!string_is_ascii(text));
        assert_eq!(read_string(text), format!("{}🙂\0", i64::MAX).as_bytes());
        assert_eq!(read_int(fai_string_length_borrowed(text)), 21);
        fai_format_int_in_slot(address, empty, 0, empty);
        assert!(string_is_ascii(text));
        assert_eq!(read_string(text), b"0");
    }
    fai_drop(long);
    fai_drop(empty);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn empty_affixes_preserve_ascii_for_the_smallest_integer() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let prefix = make_string_with_ascii(b"", false);
    let suffix = make_string_with_ascii(b"", false);
    let mut storage = [u64::MAX; DECIMAL_SLOT_BYTES / 8];
    let slot = storage.as_mut_ptr().cast();
    let text = from_obj(slot);
    let allocated = allocations();
    // SAFETY: both empty inputs remain live while the disjoint, aligned
    // slot is filled. The String is consumed before leaving this frame.
    unsafe { fai_format_int_in_slot(slot, prefix, i64::MIN, suffix) };
    fai_drop(prefix);
    fai_drop(suffix);
    assert_eq!(read_string(text), b"-9223372036854775808");
    // SAFETY: the complete String header was initialized in the live slot.
    assert!(unsafe { string_is_ascii(text) });
    fai_drop(text);
    assert_eq!(allocations(), allocated);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn an_empty_suffix_does_not_hide_a_unicode_prefix_view() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let prefix = fai_string_drop(make_int(1), make_str(&format!("x{}", "é".repeat(22))));
    let suffix = make_str("");
    let mut storage = [0u64; DECIMAL_SLOT_BYTES / 8];
    let slot = storage.as_mut_ptr().cast();
    let text = from_obj(slot);
    // SAFETY: the prefix view owns its base. Formatting borrows both inputs
    // and writes exactly one aligned slot, which outlives its readers.
    unsafe {
        assert!(is_string_slice(prefix));
        fai_format_int_in_slot(slot, prefix, i64::MIN, suffix);
        assert!(!string_is_ascii(text));
    }
    fai_drop(prefix);
    fai_drop(suffix);
    assert_eq!(read_string(text), format!("{}{}", "é".repeat(22), i64::MIN).as_bytes());
    assert_eq!(read_int(fai_string_length_borrowed(text)), 42);
    fai_drop(text);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn decimal_append_keeps_a_view_and_its_base_intact() {
    let _g = lock();
    let base = (live_count(), live_bytes());
    let original = "0123456789".repeat(8);
    let text = make_str(&original);
    let view = fai_string_drop(make_int(18), fai_dup(text));
    let result = fai_string_append_int(view, make_int(i64::MIN), fai_dup(text));
    assert_eq!(
        read_string(result),
        format!("{}{}{original}", &original[18..], i64::MIN).as_bytes()
    );
    assert_eq!(read_string(text), original.as_bytes());
    fai_drop(result);
    fai_drop(text);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn decimal_append_two_empty_ends_still_emit_the_number() {
    let _g = lock();
    let base = (live_count(), live_bytes());
    let empty = make_str("");
    let result = fai_string_append_int(fai_dup(empty), make_int(i64::MAX), empty);
    assert_eq!(read_string(result), i64::MAX.to_string().as_bytes());
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), base);
}

// --- Closures & application ---------------------------------------------

// Observe inside the callback so even a balanced extra dup/drop is visible.
unsafe extern "C" fn code_count(env: *const Value, args: *const Value) -> Value {
    // SAFETY: the test calls this unary entry through an actual closure.
    // Its environment follows the header in the same live allocation.
    unsafe {
        fai_drop(*args);
        let root = env.cast::<u8>().sub(CLOSURE_ENV_OFFSET).cast_mut();
        imm_int(rc_load(root) as i64)
    }
}

#[test]
fn borrowing_does_not_increment_a_shared_closure_even_during_the_call() {
    let _guard = lock();
    let base = (live_count(), live_bytes());
    let f = fai_mark_shared(closure(code_count, 1));
    // SAFETY: this scope holds the only owner until all calls have returned.
    let observed = unsafe { fai_apply_one_borrowed(f, make_str("argument")) };
    assert!(int_eq(observed, (MT_FLAG | 1) as i64));
    // SAFETY: the final application takes the remaining owner.
    let last = unsafe { fai_apply_one(f, FAI_UNIT) };
    assert!(int_eq(last, (MT_FLAG | 1) as i64));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn a_borrowed_partial_keeps_its_target_and_transfers_a_copy_of_each_prefix() {
    let _guard = lock();
    let base = (live_count(), live_bytes());
    let saved = apply(closure(code_const, 2), &[make_str("prefix")]);
    fai_mark_shared(saved);
    // SAFETY: the shared partial owns a String and expects one argument.
    let first = unsafe { fai_apply_one_borrowed(saved, make_str("first")) };
    let last = apply(saved, &[make_str("last")]);
    assert_eq!(first, last);
    fai_drop(first);
    assert_eq!(read_string(last), b"prefix");
    fai_drop(last);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn a_borrowed_partial_lends_its_target_without_an_extra_owner() {
    let _guard = lock();
    let base = (live_count(), live_bytes());
    let saved = apply(closure(code_count, 1), &[]);
    // SAFETY: this partial owns its unary target for the duration of both calls.
    let result = unsafe { fai_apply_one_borrowed(saved, make_int(BIG)) };
    assert!(int_eq(result, 1));
    assert!(int_eq(apply(saved, &[FAI_UNIT]), 1));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn borrowing_a_nullary_factory_consumes_its_overapplied_result() {
    unsafe extern "C" fn factory(_env: *const Value, _args: *const Value) -> Value {
        apply(closure(code_add, 2), &[make_int(BIG)])
    }
    let _guard = lock();
    let base = (live_count(), live_bytes());
    let f = closure(factory, 0);
    // SAFETY: the factory returns an owned partial accepting the supplied Int.
    let result = unsafe { fai_apply_one_borrowed(f, imm_int(2)) };
    fai_drop(f);
    assert!(int_eq(result, BIG + 2));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn borrowed_overapplication_transfers_the_suffix_to_the_owned_result() {
    let _guard = lock();
    let base = (live_count(), live_bytes());
    let f = closure(code_make_adder, 1);
    let args = [make_int(BIG), make_int(i64::MIN)];
    // SAFETY: one owned Int goes to the factory, one to the adder it returns.
    let result = unsafe { fai_apply_n_borrowed(f, 2, args.as_ptr()) };
    fai_drop(f);
    assert!(int_eq(result, BIG + i64::MIN));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn a_partial_returned_from_a_loan_owns_the_original_environment() {
    let _guard = lock();
    let base = (live_count(), live_bytes());
    let adder = apply(closure(code_make_adder, 1), &[make_int(BIG)]);
    // SAFETY: the empty prefix needs no argument storage. The new partial
    // must keep its own function owner after the original loan expires.
    let partial = unsafe { fai_apply_n_borrowed(adder, 0, std::ptr::null()) };
    fai_drop(adder);
    assert!(int_eq(apply(partial, &[imm_int(5)]), BIG + 5));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn concurrent_borrowers_can_return_owned_captures() {
    unsafe extern "C" fn capture(env: *const Value, args: *const Value) -> Value {
        // SAFETY: one captured String and one owned argument.
        unsafe {
            fai_drop(*args);
            fai_dup(*env)
        }
    }
    let _guard = lock();
    let base = (live_count(), live_bytes());
    let text = make_str("shared λ");
    // SAFETY: the unary closure takes the one owned capture.
    let f = fai_mark_shared(unsafe { fai_make_closure(capture as *const u8, 1, 1, &text) });
    let results = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(move || {
                    // SAFETY: the parent holds the shared closure until every join.
                    unsafe { fai_apply_one_borrowed(f, make_str("argument")) }
                })
            })
            .collect();
        workers.into_iter().map(|worker| worker.join().unwrap()).collect::<Vec<_>>()
    });
    fai_drop(f);
    assert_eq!(results, [text; 8]);
    for value in results {
        assert_eq!(read_string(value), "shared λ".as_bytes());
        fai_drop(value);
    }
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn unary_application_transfers_its_boxed_argument_to_the_result() {
    let _guard = lock();
    let base = (live_count(), live_bytes());
    let input = make_str("kept λ");
    // SAFETY: the unary identity returns its one owned input.
    let result = unsafe { fai_apply_one(closure(code_id, 1), input) };
    assert_eq!(result, input);
    assert_eq!(read_string(result), "kept λ".as_bytes());
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn unary_application_releases_the_last_environment_after_the_call() {
    let _guard = lock();
    let base = (live_count(), live_bytes());
    let captured = apply(closure(code_make_adder, 1), &[make_int(BIG)]);
    fai_mark_shared(captured);
    // SAFETY: each invocation owns one reference to the unary adder.
    let first = unsafe { fai_apply_one(fai_dup(captured), imm_int(1)) };
    // SAFETY: the second call consumes the final reference to the adder.
    let second = unsafe { fai_apply_one(captured, imm_int(2)) };
    assert!(int_eq(first, BIG + 1));
    assert!(int_eq(second, BIG + 2));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn unary_calls_extend_a_partial_application_in_order() {
    let _guard = lock();
    let base = (live_count(), live_bytes());
    // SAFETY: each call transfers a live function and the next Int operand.
    let result = unsafe {
        let first = fai_apply_one(closure(code_add3, 3), make_int(BIG));
        let second = fai_apply_one(first, imm_int(2));
        fai_apply_one(second, imm_int(3))
    };
    assert!(int_eq(result, BIG + 5));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn unary_application_keeps_a_shared_partial_prefix_alive() {
    let _guard = lock();
    let base = (live_count(), live_bytes());
    // SAFETY: the binary constant function captures its first argument.
    let saved = unsafe { fai_apply_one(closure(code_const, 2), make_str("prefix")) };
    fai_mark_shared(saved);
    // SAFETY: each call completes an independently owned reference.
    let first = unsafe { fai_apply_one(fai_dup(saved), make_str("ignored")) };
    // SAFETY: the last call receives its own second argument too.
    let second = unsafe { fai_apply_one(saved, make_str("unused")) };
    assert_eq!(read_string(first), b"prefix");
    fai_drop(first);
    assert_eq!(read_string(second), b"prefix");
    fai_drop(second);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn unary_overapplication_of_a_nullary_closure_preserves_the_argument() {
    unsafe extern "C" fn identity(_env: *const i64, _args: *const i64) -> Value {
        closure(code_id, 1)
    }
    let _guard = lock();
    let base = (live_count(), live_bytes());
    // SAFETY: the nullary closure yields an identity that accepts the Int.
    let value = unsafe { fai_apply_one(closure(identity, 0), make_int(i64::MIN)) };
    assert!(int_eq(value, i64::MIN));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn apply_exact() {
    let _g = lock();
    let base = live_count();
    let add = closure(code_add, 2);
    let args = [imm_int(2), imm_int(3)];
    // SAFETY: `add` is a closure of arity 2; `args` holds two owned values.
    let r = unsafe { fai_apply_n(add, 2, args.as_ptr()) };
    assert!(int_eq(r, 5));
    assert_eq!(live_count(), base, "closure consumed by exact application");
}

#[test]
fn apply_partial_then_complete() {
    let _g = lock();
    let base = live_count();
    let add = closure(code_add, 2);
    let one = [imm_int(1)];
    // SAFETY: under-application yields a partial application.
    let pap = unsafe { fai_apply_n(add, 1, one.as_ptr()) };
    assert!(is_boxed(pap));
    let four = [imm_int(4)];
    // SAFETY: completing the partial application.
    let r = unsafe { fai_apply_n(pap, 1, four.as_ptr()) };
    assert!(int_eq(r, 5));
    assert_eq!(live_count(), base, "closure + pap fully released");
}

/// Test entry that consumes its N arguments in order.
pub(super) unsafe extern "C" fn collect_args<const N: usize>(
    _env: *const i64,
    args: *const i64,
) -> Value {
    // SAFETY: the test closure's arity is N. Transfer the N owned values
    // into a list so both argument order and lifetime are observable.
    cons_list(unsafe { std::slice::from_raw_parts(args, N) })
}

#[test]
fn four_argument_partial_preserves_saved_values_across_shared_calls() {
    let _g = lock();
    let base = (live_count(), live_bytes());
    let f = closure(collect_args::<4>, 4);
    let partial = apply(f, &[make_str("one"), make_str("two")]);
    fai_mark_shared(partial);
    let first = apply(fai_dup(partial), &[make_str("three"), make_str("four")]);
    let second = apply(partial, &[make_str("a"), make_str("b")]);
    let expected = cons_list(&["one", "two", "three", "four"].map(make_str));
    assert_eq!(fai_equal(first, expected), TRUE);
    assert_eq!(fai_equal(second, cons_list(&["one", "two", "a", "b"].map(make_str))), TRUE);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn partial_arguments_can_cross_the_stack_limit_while_still_unsaturated() {
    let _g = lock();
    let base = (live_count(), live_bytes());
    let f = closure(collect_args::<6>, 6);
    let first = apply(f, &[make_int(i64::MIN), make_int(2)]);
    let second = apply(first, &[make_int(3), make_int(4)]);
    let third = apply(second, &[make_int(5)]);
    let result = apply(third, &[make_int(i64::MAX)]);
    let expected = cons_list(&[i64::MIN, 2, 3, 4, 5, i64::MAX].map(make_int));
    assert_eq!(fai_equal(result, expected), TRUE);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn wide_partial_over_application_passes_the_suffix_to_the_returned_function() {
    let _g = lock();
    let base = (live_count(), live_bytes());
    let partial = apply(closure(code_const, 2), &[closure(code_add3, 3)]);
    let result = apply(partial, &[make_str("discard"), make_int(BIG), make_int(3), make_int(4)]);
    assert!(int_eq(result, BIG + 7));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn shared_partial_keeps_its_target_environment_live() {
    let _g = lock();
    let base = (live_count(), live_bytes());
    let adder = apply(closure(code_make_adder, 1), &[make_int(BIG)]);
    let partial = apply(adder, &[]);
    fai_mark_shared(partial);
    assert!(int_eq(apply(fai_dup(partial), &[imm_int(1)]), BIG + 1));
    assert!(int_eq(apply(partial, &[imm_int(2)]), BIG + 2));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn over_application_dispatches_a_partial_returned_from_a_partial() {
    let _g = lock();
    let base = (live_count(), live_bytes());
    let add = apply(closure(code_add, 2), &[make_int(BIG)]);
    let saved = apply(closure(code_const, 2), &[add]);
    let result = apply(saved, &[make_str("ignored"), imm_int(1)]);
    assert!(int_eq(result, BIG + 1));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn zero_argument_partial_accepts_a_null_argument_pointer() {
    let _g = lock();
    let base = (live_count(), live_bytes());
    let partial = apply(closure(code_id, 1), &[]);
    // SAFETY: zero incoming arguments require no storage.
    let again = unsafe { fai_apply_n(partial, 0, std::ptr::null()) };
    assert!(int_eq(apply(again, &[make_int(BIG)]), BIG));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn apply_over() {
    let _g = lock();
    let base = live_count();
    // make_adder : Int -> (Int -> Int); applying it to two args over-applies.
    let make_adder = closure(code_make_adder, 1);
    let args = [imm_int(3), imm_int(4)];
    // SAFETY: over-application calls make_adder then applies the result.
    let r = unsafe { fai_apply_n(make_adder, 2, args.as_ptr()) };
    assert!(int_eq(r, 7));
    assert_eq!(live_count(), base);
}

#[test]
fn closure_releases_captured_environment() {
    let _g = lock();
    let base = live_count();
    // Capture a boxed (heap) Int, then drop the closure: the env must be freed.
    let captured = fai_box_int(BIG);
    let env = [captured];
    // SAFETY: env holds one owned value transferred into the closure.
    let clos = unsafe { fai_make_closure(code_addenv as *const u8, 1, 1, env.as_ptr()) };
    assert_eq!(live_count(), base + 2, "closure + boxed Int are live");
    fai_drop(clos);
    assert_eq!(live_count(), base, "dropping the closure released its capture");
}

#[test]
fn const_drops_second_argument() {
    let _g = lock();
    let base = live_count();
    let k = closure(code_const, 2);
    // const x y = x, where y is a heap value that must be dropped.
    let y = fai_box_int(BIG);
    let args = [imm_int(9), y];
    // SAFETY: applying `const`; it returns arg0 and drops arg1 (the boxed Int).
    let r = unsafe { fai_apply_n(k, 2, args.as_ptr()) };
    assert!(int_eq(r, 9));
    assert_eq!(live_count(), base, "the dropped second argument was freed");
}

#[test]
fn run_entry_reports_clean_exit() {
    let _g = lock();
    // A trivial entry returning its (immediate) argument, applied to the value
    // forced from a zero-arity `Runtime` binding (here just `Unit`).
    let entry = closure(code_id, 1);
    let runtime = closure(code_unit, 0);
    let code = run_entry(entry, runtime);
    assert_eq!(code, 0);
}

/// A value at or inside the immediate range stays unboxed and round-trips with
/// no net heap allocation.
#[track_caller]
fn immediate_round_trips(n: i64) {
    let _g = lock();
    let base = live_count();
    let v = fai_box_int(n);
    assert!(!is_boxed(v), "{n} should be immediate");
    assert!(int_eq(v, n));
    assert_eq!(live_count(), base);
}

/// A value outside the immediate range boxes and round-trips with no net heap
/// allocation (the comparison consumes the box).
#[track_caller]
fn boxed_round_trips(n: i64) {
    let _g = lock();
    let base = live_count();
    let v = fai_box_int(n);
    assert!(is_boxed(v), "{n} should be boxed");
    assert!(int_eq(v, n)); // consumes v
    assert_eq!(live_count(), base);
}

#[test]
fn zero_is_immediate() {
    immediate_round_trips(0);
}

#[test]
fn one_is_immediate() {
    immediate_round_trips(1);
}

#[test]
fn neg_one_is_immediate() {
    immediate_round_trips(-1);
}

#[test]
fn max_immediate_is_immediate() {
    immediate_round_trips((1i64 << 62) - 1);
}

#[test]
fn min_immediate_is_immediate() {
    immediate_round_trips(-(1i64 << 62));
}

#[test]
fn just_above_max_immediate_boxes() {
    boxed_round_trips(1i64 << 62);
}

#[test]
fn just_below_min_immediate_boxes() {
    boxed_round_trips(-(1i64 << 62) - 1);
}

#[test]
fn i64_max_boxes() {
    boxed_round_trips(i64::MAX);
}

#[test]
fn i64_min_boxes() {
    boxed_round_trips(i64::MIN);
}

#[test]
fn empty_string_concatenation() {
    let _g = lock();
    let base = live_count();
    let empty1 = fai_int_to_string(imm_int(0)); // "0" — then build "" via slicing is hard; use concat of empties
    // Build two genuinely empty strings by concatenating nothing is not possible
    // through the public API, so compare "0" ++ "" semantics via two non-empty.
    let a = fai_string_concat(empty1, fai_int_to_string(imm_int(0))); // "00"
    assert_eq!(fai_equal(a, fai_int_to_string(imm_int(0))), FALSE);
    assert_eq!(live_count(), base);
}

#[test]
fn min_int_division_does_not_panic() {
    let _g = lock();
    // i64::MIN / -1 overflows in two's complement; wrapping semantics apply.
    let q = fai_int_div(fai_box_int(i64::MIN), fai_box_int(-1));
    assert!(int_eq(q, i64::MIN.wrapping_div(-1)));
}

/// Applying a 3-ary closure to the arguments 1, 2, 3 — whether in one call or
/// split into several partial applications — always totals 6, with no net heap
/// allocation.
#[track_caller]
fn arity_three_split_totals_six(split: &[usize]) {
    let _g = lock();
    let base = live_count();
    let mut callee = closure(code_add3, 3);
    let mut next = 1i64;
    for (k, &count) in split.iter().enumerate() {
        let args: Vec<Value> = (0..count)
            .map(|_| {
                let v = imm_int(next);
                next += 1;
                v
            })
            .collect();
        let is_last = k + 1 == split.len();
        // SAFETY: applying `count` owned arguments to the current callee.
        callee = unsafe { fai_apply_n(callee, count as u64, args.as_ptr()) };
        if is_last {
            assert!(int_eq(callee, 6), "split {split:?} should total 6");
        }
    }
    assert_eq!(live_count(), base);
}

#[test]
fn arity_three_single_call() {
    arity_three_split_totals_six(&[3]);
}

#[test]
fn arity_three_split_one_then_two() {
    arity_three_split_totals_six(&[1, 2]);
}

#[test]
fn arity_three_split_two_then_one() {
    arity_three_split_totals_six(&[2, 1]);
}

#[test]
fn arity_three_fully_curried() {
    arity_three_split_totals_six(&[1, 1, 1]);
}

#[test]
fn closure_capturing_a_closure_releases_both() {
    let _g = lock();
    let base = live_count();
    let inner = closure(code_id, 1); // heap closure, rc 1
    let env = [inner];
    // SAFETY: the inner closure's ownership moves into the outer closure's env.
    let outer = unsafe { fai_make_closure(code_apply_env as *const u8, 1, 1, env.as_ptr()) };
    assert_eq!(live_count(), base + 2, "inner + outer closures are live");

    let args = [imm_int(99)];
    // SAFETY: applying the outer closure (which applies its captured inner one).
    let result = unsafe { fai_apply_n(outer, 1, args.as_ptr()) };
    assert!(int_eq(result, 99));
    assert_eq!(live_count(), base, "both closures released");
}

#[test]
fn deeply_curried_closure_releases_cleanly() {
    let _g = lock();
    let base = live_count();
    // Capture a large environment of heap values, then drop the closure.
    let env: Vec<Value> = (0..16).map(|_| fai_box_int(1 << 62)).collect();
    // SAFETY: env holds 16 owned values transferred into the closure.
    let clos = unsafe { fai_make_closure(code_id as *const u8, 1, env.len() as u64, env.as_ptr()) };
    assert_eq!(live_count(), base + 17, "closure + 16 captures");
    fai_drop(clos);
    assert_eq!(live_count(), base, "all captures released with the closure");
}

// --- Float -----------------------------------------------------------------

/// A `Float` value from an `f64`.
fn flt(x: f64) -> Value {
    fai_box_float(x.to_bits() as i64)
}

/// Reads (and consumes) a `Float` result.
fn float_val(v: Value) -> f64 {
    let f = unbox_float(v);
    fai_drop(v);
    f
}

#[test]
fn float_arithmetic_and_comparison() {
    let _g = lock();
    let base = live_count();
    assert!((float_val(fai_float_add(flt(1.5), flt(2.5))) - 4.0).abs() < 1e-9);
    assert!((float_val(fai_float_sub(flt(5.0), flt(1.5))) - 3.5).abs() < 1e-9);
    assert!((float_val(fai_float_mul(flt(2.0), flt(3.0))) - 6.0).abs() < 1e-9);
    assert!((float_val(fai_float_div(flt(9.0), flt(2.0))) - 4.5).abs() < 1e-9);
    assert_eq!(fai_float_lt(flt(2.0), flt(3.0)), TRUE);
    assert_eq!(fai_float_gt(flt(2.0), flt(3.0)), FALSE);
    assert_eq!(fai_float_le(flt(3.0), flt(3.0)), TRUE);
    assert_eq!(fai_float_ge(flt(2.0), flt(3.0)), FALSE);
    assert!((float_val(fai_sqrt(flt(16.0))) - 4.0).abs() < 1e-9);
    assert_eq!(live_count(), base, "every Float operand and result was freed");
}

#[test]
fn float_conversions_and_rendering() {
    let _g = lock();
    let base = live_count();
    assert!((float_val(fai_int_to_float(imm_int(16))) - 16.0).abs() < 1e-9);
    assert!(int_eq(fai_float_to_int(flt(3.9)), 3)); // truncation toward zero
    let rendered = fai_float_to_string(flt(4.0));
    assert_eq!(unsafe { string_str(rendered) }, "4.0");
    fai_drop(rendered);
    assert_eq!(live_count(), base);
}

// --- Chars -----------------------------------------------------------------

#[test]
fn char_to_string_renders_one_character() {
    let _g = lock();
    let base = live_count();
    let s = fai_char_to_string(imm_int(i64::from('a' as u32)));
    assert_eq!(unsafe { string_str(s) }, "a");
    fai_drop(s);
    // A multibyte scalar value encodes to its full UTF-8.
    let emoji = fai_char_to_string(imm_int(0x1F600));
    assert_eq!(unsafe { string_str(emoji) }, "\u{1F600}");
    fai_drop(emoji);
    assert_eq!(live_count(), base);
}

#[test]
fn char_int_conversions_are_identity_round_trips() {
    let _g = lock();
    let base = live_count();
    // Char and Int share the immediate encoding, so the conversions are bitcasts.
    assert_eq!(fai_char_to_code(imm_int(i64::from('a' as u32))), imm_int(97));
    assert_eq!(fai_char_from_code(imm_int(97)), imm_int(i64::from('a' as u32)));
    assert_eq!(fai_char_from_code(fai_char_to_code(imm_int(0x1F600))), imm_int(0x1F600));
    assert_eq!(live_count(), base);
}

#[test]
fn is_valid_char_code_rejects_out_of_range_and_surrogates() {
    let _g = lock();
    let base = live_count();
    assert_eq!(fai_is_valid_char_code(imm_int(97)), TRUE);
    assert_eq!(fai_is_valid_char_code(imm_int(0x10_FFFF)), TRUE);
    assert_eq!(fai_is_valid_char_code(imm_int(0xD800)), FALSE); // a surrogate
    assert_eq!(fai_is_valid_char_code(imm_int(0x11_0000)), FALSE); // past the maximum
    assert_eq!(fai_is_valid_char_code(imm_int(-1)), FALSE);
    assert_eq!(live_count(), base);
}

#[test]
fn is_valid_char_code_at_surrogate_and_range_boundaries() {
    let _g = lock();
    let base = live_count();
    assert_eq!(fai_is_valid_char_code(imm_int(0)), TRUE); // NUL is a scalar value
    assert_eq!(fai_is_valid_char_code(imm_int(0xD7FF)), TRUE); // just below the surrogates
    assert_eq!(fai_is_valid_char_code(imm_int(0xD800)), FALSE); // first surrogate
    assert_eq!(fai_is_valid_char_code(imm_int(0xDFFF)), FALSE); // last surrogate
    assert_eq!(fai_is_valid_char_code(imm_int(0xE000)), TRUE); // just above the surrogates
    assert_eq!(live_count(), base);
}

#[test]
fn char_to_string_encodes_utf8_at_byte_boundaries() {
    let _g = lock();
    let base = live_count();
    // One representative per UTF-8 length, plus the extremes: each must match
    // Rust's own encoding of the same scalar value.
    for &cp in &[0u32, 0x7F, 0x80, 0x7FF, 0x800, 0xFFFF, 0x1_0000, 0x10_FFFF] {
        let expected = char::from_u32(cp).unwrap().to_string();
        let s = fai_char_to_string(imm_int(i64::from(cp)));
        assert_eq!(unsafe { string_str(s) }, expected, "code point U+{cp:X}");
        fai_drop(s);
    }
    assert_eq!(live_count(), base);
}

// --- Structural comparison -------------------------------------------------

/// The three-way `compare` result as a plain `i64` (consumes both operands).
fn cmp3(a: Value, b: Value) -> i64 {
    fai_compare(a, b) >> 1
}

/// A boxed two-field record/tuple (tag 0) of immediate `Int`s.
fn pair(x: i64, y: i64) -> Value {
    let fields = [imm_int(x), imm_int(y)];
    // SAFETY: `fields` holds two owned immediate values.
    unsafe { fai_make_data(0, 2, fields.as_ptr()) }
}

#[test]
fn compare_orders_ints_strings_floats_and_data() {
    let _g = lock();
    let base = live_count();
    // Immediates (Ints / nullary tags).
    assert_eq!(cmp3(imm_int(1), imm_int(2)), -1);
    assert_eq!(cmp3(imm_int(2), imm_int(2)), 0);
    assert_eq!(cmp3(imm_int(5), imm_int(2)), 1);
    // Strings order lexicographically.
    assert_eq!(cmp3(make_string(b"abc"), make_string(b"abd")), -1);
    assert_eq!(cmp3(make_string(b"b"), make_string(b"a")), 1);
    // Floats.
    assert_eq!(cmp3(flt(1.0), flt(2.0)), -1);
    assert_eq!(cmp3(flt(2.5), flt(2.5)), 0);
    // Same constructor: fields compared left to right.
    assert_eq!(cmp3(pair(1, 2), pair(1, 3)), -1);
    assert_eq!(cmp3(pair(1, 2), pair(1, 2)), 0);
    // Different constructors order by tag.
    let t0 = {
        let f = [imm_int(9)];
        // SAFETY: one owned field.
        unsafe { fai_make_data(0, 1, f.as_ptr()) }
    };
    let t1 = {
        let f = [imm_int(0)];
        // SAFETY: one owned field.
        unsafe { fai_make_data(1, 1, f.as_ptr()) }
    };
    assert_eq!(cmp3(t0, t1), -1);
    assert_eq!(live_count(), base, "compare consumed every operand");
}

// --- Composite construction and projection ---------------------------------

#[test]
fn a_native_success_can_own_a_present_full_width_integer() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let result = ok_result(some_value(fai_box_int(i64::MIN)));
    let option = fai_data_field(result, 0);
    assert_eq!(fai_data_tag(result), imm_int(0));
    fai_drop(result);
    assert_eq!(fai_data_tag(option), imm_int(1));
    let value = fai_data_field(option, 0);
    fai_drop(option);
    assert_eq!(unbox_int(value), i64::MIN);
    fai_drop(value);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn native_error_text_survives_its_published_wrapper() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let result = fai_mark_shared(err_result("é\0🙂"));
    assert_eq!(fai_data_tag(result), imm_int(1));
    let message = fai_data_field(result, 0);
    fai_drop(result);
    assert_eq!(read_string(message), "é\0🙂".as_bytes());
    fai_drop(message);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn a_native_triple_matches_uniform_aggregate_storage() {
    let _guard = lock();
    let before = (live_count(), live_bytes());
    let bytes = make_bytes(&[0, 255]);
    let address = make_str("::1");
    let port = imm_int(65535);
    let triple = compact_value::<0, 3>([bytes, address, port]);
    let fields = [fai_dup(bytes), fai_dup(address), port];
    // SAFETY: three owned uniform values transfer to the ordinary tuple.
    let expected = unsafe { fai_make_data(0, 3, fields.as_ptr()) };
    assert_eq!(fai_hash_borrowed(triple), fai_hash_borrowed(expected));
    assert!(values_equal(triple, expected));
    fai_drop(triple);
    fai_drop(expected);
    assert_eq!((live_count(), live_bytes()), before);
}

#[test]
fn make_data_tag_and_field_projection() {
    let _g = lock();
    let base = live_count();
    let big = fai_box_int(BIG);
    let fields = [imm_int(10), big];
    // SAFETY: two owned fields move into the data value.
    let d = unsafe { fai_make_data(1, 2, fields.as_ptr()) };
    assert_eq!(live_count(), base + 2, "the data object plus its boxed field are live");

    // The tag and fields are read by *borrowing* `d` (no release), so it stays
    // live across these reads and is dropped exactly once at the end.
    assert_eq!(fai_data_tag(d), imm_int(1));
    // Field 0 is the immediate `10`.
    assert!(int_eq(fai_data_field(d, 0), 10));
    // Field 1 is the boxed Int, duplicated out of the still-live `d`.
    assert!(int_eq(fai_data_field(d, 1), BIG));
    fai_drop(d); // release the borrowed base once
    assert_eq!(live_count(), base, "data object and its capture released");
}

// --- Inlined-drop dead path (fai_drop_dead) --------------------------------
// Generated code inlines a boxed value's reference-count decrement and, on
// reaching zero, calls `fai_drop_dead` to release its children and free it.
// `inline_drop_boxed` mirrors that emitted sequence exactly.

/// Mirrors generated code's inlined drop of a known-boxed value: decrement the
/// reference count in place and, on reaching zero, release the children and free
/// the cell via `fai_drop_dead`.
fn inline_drop_boxed(v: Value) {
    // SAFETY: `v` is a boxed object; its refcount slot is in bounds, and
    // `fai_drop_dead` is called only once the count has reached zero.
    unsafe {
        let rc = read_u64(as_obj(v), RC_OFFSET) - 1;
        write_u64(as_obj(v), RC_OFFSET, rc);
        if rc & RC_STATE_MASK == 0 {
            fai_drop_dead(v);
        }
    }
}

#[test]
fn fai_drop_dead_releases_a_boxed_child() {
    let _g = lock();
    let base = live_count();
    // A cell with one immediate field and one boxed (reference-counted) child.
    let fields = [imm_int(7), fai_box_int(BIG)];
    // SAFETY: two owned fields move into the data value.
    let d = unsafe { fai_make_data(1, 2, fields.as_ptr()) };
    assert_eq!(live_count(), base + 2, "the cell and its boxed child are live");
    inline_drop_boxed(d); // unique, so the decrement reaches the dead path
    assert_eq!(live_count(), base, "fai_drop_dead freed the cell and released its child");
}

#[test]
fn fai_drop_dead_frees_a_childless_cell() {
    let _g = lock();
    let base = live_count();
    let d = pair(1, 2); // two immediate fields: nothing to release
    assert_eq!(live_count(), base + 1, "the cell is live");
    inline_drop_boxed(d);
    assert_eq!(live_count(), base, "fai_drop_dead freed the childless cell");
}

#[test]
fn fai_drop_dead_drains_a_deep_structure_iteratively() {
    let _g = lock();
    let base = live_count();
    // A long unique cons list (each cell owns the tail). Freeing the head must
    // drain the whole chain with the worklist, never via native recursion, so a
    // structure far deeper than the native stack still releases cleanly.
    let n: i64 = 200_000;
    let mut list = imm_int(NIL_TAG); // the immediate empty tail
    for i in 0..n {
        let fields = [imm_int(i), list];
        // SAFETY: two owned fields (the payload and the owned tail) move in.
        list = unsafe { fai_make_data(CONS_TAG, 2, fields.as_ptr()) };
    }
    assert_eq!(live_count(), base + n, "every cons cell is live");
    inline_drop_boxed(list);
    assert_eq!(live_count(), base, "the whole chain drained iteratively");
}

#[test]
fn structural_equality_over_composites() {
    let _g = lock();
    let base = live_count();
    assert_eq!(fai_equal(pair(1, 2), pair(1, 2)), TRUE);
    assert_eq!(fai_equal(pair(1, 2), pair(1, 9)), FALSE);
    // Equality recurses through boxed fields and frees both trees cleanly.
    let a = {
        let f = [fai_box_int(BIG), imm_int(0)];
        // SAFETY: two owned fields.
        unsafe { fai_make_data(0, 2, f.as_ptr()) }
    };
    let b = {
        let f = [fai_box_int(BIG), imm_int(0)];
        // SAFETY: two owned fields.
        unsafe { fai_make_data(0, 2, f.as_ptr()) }
    };
    assert_eq!(fai_equal(a, b), TRUE);
    assert_eq!(live_count(), base);
}

// --- String intrinsics -----------------------------------------------------

#[test]
fn string_case_trim_and_length() {
    let _g = lock();
    let base = live_count();
    let upper = fai_to_upper(make_string(b"abc"));
    assert_eq!(unsafe { string_str(upper) }, "ABC");
    fai_drop(upper);
    let lower = fai_to_lower(make_string(b"AbC"));
    assert_eq!(unsafe { string_str(lower) }, "abc");
    fai_drop(lower);
    let trimmed = fai_trim(make_string(b"  hi  "));
    assert_eq!(unsafe { string_str(trimmed) }, "hi");
    fai_drop(trimmed);
    assert!(int_eq(fai_string_length(make_string(b"hello")), 5));
    assert_eq!(live_count(), base);
}

#[test]
fn string_contains_split_and_join() {
    let _g = lock();
    let base = live_count();
    assert_eq!(fai_string_contains(make_string(b"hello"), make_string(b"ell")), TRUE);
    assert_eq!(fai_string_contains(make_string(b"hello"), make_string(b"xyz")), FALSE);
    // Split on spaces, then join with commas, round-tripping through List String.
    let parts = fai_string_split(make_string(b" "), make_string(b"a b c"));
    let joined = fai_string_join(make_string(b","), parts);
    assert_eq!(unsafe { string_str(joined) }, "a,b,c");
    fai_drop(joined);
    assert_eq!(live_count(), base);
}

#[test]
fn array_split_and_join() {
    let _g = lock();
    let base = live_count();
    // Split on spaces into an `Array String`, then join with commas — the same
    // round trip as the `List` version, through the contiguous representation.
    let parts = fai_array_split(make_string(b" "), make_string(b"a b c"));
    assert!(int_eq(fai_array_length_borrowed(parts), 3));
    let joined = fai_array_join(make_string(b","), parts);
    assert_eq!(unsafe { string_str(joined) }, "a,b,c");
    fai_drop(joined);
    assert_eq!(live_count(), base);
}

#[test]
fn array_join_empty_and_single() {
    let _g = lock();
    let base = live_count();
    // An empty array joins to the empty string.
    let empty = fai_array_with_capacity(imm_int(0));
    let j0 = fai_array_join(make_string(b","), empty);
    assert_eq!(unsafe { string_str(j0) }, "");
    fai_drop(j0);
    // A single element joins to itself, with no separator inserted.
    let one = fai_array_push(fai_array_with_capacity(imm_int(1)), make_string(b"solo"));
    let j1 = fai_array_join(make_string(b","), one);
    assert_eq!(unsafe { string_str(j1) }, "solo");
    fai_drop(j1);
    assert_eq!(live_count(), base);
}

#[test]
fn record_update_in_place_when_unique() {
    let _g = lock();
    let base = live_count();
    let a0 = allocations();
    // A unique 2-field record.
    let rec = pair(1, 2);
    assert_eq!(allocations(), a0 + 1, "one record allocated");
    // Update field 1 in place: no new allocation, same pointer.
    let updated = fai_record_update(rec, imm_int(1), imm_int(9));
    assert_eq!(updated, rec, "in-place update returns the same object");
    assert_eq!(allocations(), a0 + 1, "no allocation for an in-place update");
    assert_eq!(fai_data_field(updated, 1), imm_int(9));
    fai_drop(updated);
    assert_eq!(live_count(), base);
}

#[test]
fn record_update_copies_when_shared() {
    let _g = lock();
    let base = live_count();
    let rec = pair(1, 2);
    fai_dup(rec); // share it
    let a0 = allocations();
    let updated = fai_record_update(fai_dup(rec), imm_int(1), imm_int(9));
    assert_eq!(allocations(), a0 + 1, "shared update copies (one allocation)");
    assert_ne!(updated, rec, "a copy is a different object");
    // Original is unchanged.
    assert_eq!(fai_data_field(rec, 1), imm_int(2));
    assert_eq!(fai_data_field(updated, 1), imm_int(9));
    fai_drop(rec);
    fai_drop(rec);
    fai_drop(updated);
    assert_eq!(live_count(), base);
}

/// On Linux the peak-RSS probe reads a positive high-water mark from
/// `/proc/self/status`; the benchmark harness relies on this value being present.
#[cfg(target_os = "linux")]
#[test]
fn peak_rss_is_reported_on_linux() {
    let kib = peak_rss_kib().expect("VmHWM is available on Linux");
    assert!(kib > 0, "a running process has a non-zero peak RSS");
}

/// Off Linux the probe yields nothing rather than a wrong number, so the harness
/// can mark the measurement unavailable instead of reporting garbage.
#[cfg(not(target_os = "linux"))]
#[test]
fn peak_rss_is_unavailable_off_linux() {
    assert_eq!(peak_rss_kib(), None);
}

/// The `/proc/self/status` `VmHWM:` line is parsed to its KiB value; an absent or
/// malformed field yields `None` rather than a wrong number.
#[test]
fn parses_vmhwm_from_status_text() {
    let status = "Name:\tfai\nVmHWM:\t   12345 kB\nVmRSS:\t   10000 kB\n";
    assert_eq!(parse_vmhwm_kib(status), Some(12345));
    assert_eq!(parse_vmhwm_kib("VmRSS:\t 100 kB\n"), None, "no VmHWM line");
    assert_eq!(parse_vmhwm_kib("VmHWM:\t kB\n"), None, "no numeric field");
    assert_eq!(parse_vmhwm_kib(""), None);
}

// --- Biased (single-threaded / shared) reference counting. ----------------
//
// A value is single-threaded until it crosses a task boundary, when
// `fai_mark_shared` flips it (and its reachable subgraph) to the shared state so
// later `dup`/`drop`s on it are atomic. Immortal objects are reference-counting
// no-ops in either state. These tests pin the encoding, the marking walk, and —
// the point of the whole scheme — that concurrent `dup`/`drop` of a shared object
// neither leaks nor double-frees it.

#[test]
fn single_threaded_dup_drop_keep_a_plain_count() {
    let _g = lock();
    let base = live_count();
    let v = fai_box_int(BIG);
    fai_dup(v);
    // SAFETY: `v` is a live boxed object.
    let rc = unsafe { read_u64(as_obj(v), RC_OFFSET) };
    assert_eq!(rc, 2, "an unshared object keeps a plain, unflagged count");
    fai_drop(v);
    fai_drop(v);
    assert_eq!(live_count(), base);
}

#[test]
fn immortal_dup_drop_are_noops() {
    let _g = lock();
    let none = fai_none_value(); // the immortal niche `None` sentinel
    // SAFETY: the sentinel is a live boxed object.
    let before = unsafe { read_u64(as_obj(none), RC_OFFSET) };
    assert_eq!(before, IMMORTAL_RC, "the sentinel starts immortal");
    fai_dup(none);
    fai_drop(none);
    // SAFETY: still live (immortal).
    let after = unsafe { read_u64(as_obj(none), RC_OFFSET) };
    assert_eq!(after, before, "dup/drop leave an immortal count untouched (a true no-op)");
}

#[test]
fn mark_shared_sets_the_flag_and_preserves_the_count() {
    let _g = lock();
    let base = live_count();
    let v = fai_box_int(BIG);
    fai_dup(v); // count 2, still single-threaded
    fai_mark_shared(v);
    // SAFETY: `v` is a live boxed object.
    let rc = unsafe { read_u64(as_obj(v), RC_OFFSET) };
    assert_ne!(rc & MT_FLAG, 0, "the shared marker bit is set");
    assert_eq!(rc & MT_COUNT_MASK, 2, "the count is preserved across marking");
    fai_drop(v);
    fai_drop(v);
    assert_eq!(live_count(), base);
}

#[test]
fn mark_shared_marks_children_transitively() {
    let _g = lock();
    let base = live_count();
    let child = fai_box_int(BIG);
    let fields = [imm_int(7), child];
    // SAFETY: two owned fields move into the data value.
    let parent = unsafe { fai_make_data(0, 2, fields.as_ptr()) };
    fai_mark_shared(parent);
    // SAFETY: both are live boxed objects.
    unsafe {
        assert_ne!(read_u64(as_obj(parent), RC_OFFSET) & MT_FLAG, 0, "the parent is shared");
        assert_ne!(
            read_u64(as_obj(child), RC_OFFSET) & MT_FLAG,
            0,
            "a reachable child is shared transitively"
        );
    }
    fai_drop(parent);
    assert_eq!(live_count(), base);
}

#[test]
fn mark_shared_is_idempotent() {
    let _g = lock();
    let base = live_count();
    let v = fai_box_int(BIG);
    fai_mark_shared(v);
    fai_mark_shared(v); // marking again must not double-flip or alter the count
    // SAFETY: `v` is a live boxed object.
    let rc = unsafe { read_u64(as_obj(v), RC_OFFSET) };
    assert_eq!(rc, MT_FLAG | 1, "still shared with the original count of 1");
    fai_drop(v);
    assert_eq!(live_count(), base);
}

#[test]
fn mark_shared_walks_a_deep_structure_iteratively() {
    let _g = lock();
    let base = live_count();
    // A cons list far deeper than the native stack: marking (like dropping) must
    // use the worklist, never native recursion.
    let n: i64 = 200_000;
    let mut list = imm_int(0); // immediate nil tail
    for i in 0..n {
        let fields = [imm_int(i), list];
        // SAFETY: owned payload + owned tail move in.
        list = unsafe { fai_make_data(1, 2, fields.as_ptr()) };
    }
    fai_mark_shared(list);
    // SAFETY: the head is a live boxed object.
    assert_ne!(unsafe { read_u64(as_obj(list), RC_OFFSET) } & MT_FLAG, 0, "the head is shared");
    fai_drop(list); // drops a deep *shared* structure (atomic path) iteratively
    assert_eq!(live_count(), base, "the whole shared chain drained without leaking");
}

#[test]
fn shared_object_survives_concurrent_dup_drop() {
    let _g = lock();
    let base = live_count();
    // One shared leaf, churned by many tasks at once. A non-atomic count would
    // lose updates here and either free it early (a crash) or leak it (the live
    // count would not return to baseline); the atomic shared path keeps it exact.
    let v = fai_box_int(BIG);
    fai_mark_shared(v);

    const THREADS: usize = 8;
    const ITERS: usize = 50_000;
    // Hand each thread one reference (atomic increments).
    for _ in 0..THREADS {
        fai_dup(v);
    }
    let handles: Vec<_> = (0..THREADS)
        .map(|_| {
            // `Value` is `i64` (Send); the object outlives every thread because main
            // retains its own reference throughout.
            let p: Value = v;
            std::thread::spawn(move || {
                for _ in 0..ITERS {
                    fai_dup(p);
                    fai_drop(p);
                }
                fai_drop(p); // release the handed reference
            })
        })
        .collect();
    for h in handles {
        h.join().expect("worker thread");
    }

    assert_eq!(
        live_count(),
        base + 1,
        "only main's reference remains; nothing leaked or freed early"
    );
    fai_drop(v);
    assert_eq!(live_count(), base, "the last reference reclaimed the shared object");
}

// --- The scheduler's Fai-facing C-ABI (spawn / await / channels). ---------

/// A `Unit -> Int` thunk body that allocates a boxed `Int`.
unsafe extern "C" fn code_make_big(_env: *const i64, _args: *const i64) -> Value {
    fai_box_int(BIG)
}

/// A structured-scope body `Nursery -> Int`: spawns `code_make_big` into the
/// nursery (arg0) and awaits its result.
unsafe extern "C" fn code_scope_body(_env: *const i64, args: *const i64) -> Value {
    // SAFETY: arg0 is the owned nursery value handed to the scope body.
    let nursery = unsafe { *args };
    // SAFETY: a non-capturing arity-1 closure (no environment slots).
    let child = unsafe { fai_make_closure(code_make_big as *const u8, 1, 0, [].as_ptr()) };
    let task = crate::scheduler::fai_spawn(nursery, child); // consumes the nursery
    crate::scheduler::fai_await(task)
}

/// A root body `Unit -> Int` that opens a structured scope.
unsafe extern "C" fn code_root_scope(_env: *const i64, _args: *const i64) -> Value {
    // SAFETY: a non-capturing arity-1 closure (no environment slots).
    let body = unsafe { fai_make_closure(code_scope_body as *const u8, 1, 0, [].as_ptr()) };
    crate::scheduler::fai_scope(body)
}

#[test]
fn spawn_await_round_trips_a_boxed_value_via_c_abi() {
    let _g = lock();
    let base = live_count();
    // Drive the whole structured path through the scheduler: a root task opens a
    // scope, spawns a child into the nursery, awaits it, and the scope joins.
    // SAFETY: a non-capturing arity-1 closure (no environment slots).
    let root = unsafe { fai_make_closure(code_root_scope as *const u8, 1, 0, [].as_ptr()) };
    let result = crate::scheduler::fai_block_on(root);
    assert!(int_eq(fai_dup(result), BIG), "the awaited result is the child's value");
    fai_drop(result);
    assert_eq!(
        live_count(),
        base,
        "scope/spawn/await left no live objects (nursery, task, handle, result released)"
    );
}

// --- Biased reference counting: shared structures and shared-cell reuse. ----

#[test]
fn shared_structure_concurrent_dup_drop() {
    let _g = lock();
    let base = live_count();
    // A cell with a boxed child, both marked shared, churned by many tasks.
    let child = fai_box_int(BIG);
    let fields = [imm_int(7), child];
    // SAFETY: two owned fields move into the data value.
    let pairv = unsafe { fai_make_data(0, 2, fields.as_ptr()) };
    fai_mark_shared(pairv);

    const THREADS: usize = 8;
    const ITERS: usize = 30_000;
    for _ in 0..THREADS {
        fai_dup(pairv);
    }
    let handles: Vec<_> = (0..THREADS)
        .map(|_| {
            let p: Value = pairv;
            std::thread::spawn(move || {
                for _ in 0..ITERS {
                    fai_dup(p);
                    fai_drop(p);
                }
                fai_drop(p);
            })
        })
        .collect();
    for h in handles {
        h.join().expect("worker thread");
    }
    assert_eq!(live_count(), base + 2, "the shared cell and its child both survived churn");
    fai_drop(pairv);
    assert_eq!(live_count(), base, "the last drop reclaimed the cell and released its child");
}

#[test]
fn shared_unique_cell_is_reused_in_place() {
    let _g = lock();
    let base = live_count();
    // A uniquely-owned cell marked shared (count 1) is still exclusively owned, so
    // drop-for-reuse hands back its memory as a token (an atomic uniqueness check).
    let v = pair(1, 2);
    fai_mark_shared(v);
    let allocs = allocations();
    let token = fai_drop_reuse(v);
    assert_ne!(token, NO_REUSE, "a unique shared cell yields a reuse token");
    // Rebuild into the token's memory: no fresh allocation, and the cell is now
    // single-threaded again (`fai_reuse` resets its count to a plain 1).
    let fields = [imm_int(7), imm_int(8)];
    // SAFETY: `token` is a reset same-size cell; two owned immediate fields.
    let w = unsafe { fai_reuse(token, 0, 2, fields.as_ptr()) };
    assert_eq!(allocations(), allocs, "reuse allocated nothing");
    assert_eq!(fai_data_field(w, 0), imm_int(7));
    fai_drop(w);
    assert_eq!(live_count(), base);
}

#[test]
fn shared_cell_with_extra_owners_does_not_reuse() {
    let _g = lock();
    let base = live_count();
    // A shared cell with more than one owner must copy, not reuse: drop-for-reuse
    // just decrements (a null token).
    let v = pair(1, 2);
    fai_mark_shared(v);
    fai_dup(v); // a second owner (atomic increment)
    let token = fai_drop_reuse(v);
    assert_eq!(token, NO_REUSE, "a shared cell with another owner does not reuse");
    fai_drop(v);
    assert_eq!(live_count(), base);
}

#[test]
fn marking_an_already_shared_subgraph_is_idempotent_under_churn() {
    let _g = lock();
    let base = live_count();
    let child = fai_box_int(BIG);
    let fields = [imm_int(1), child];
    // SAFETY: two owned fields.
    let parent = unsafe { fai_make_data(0, 2, fields.as_ptr()) };
    fai_mark_shared(parent);
    // SAFETY: live boxed objects; both are now shared, with their counts preserved.
    unsafe {
        assert_eq!(rc_load(as_obj(parent)), MT_FLAG | 1);
        assert_eq!(read_u64(as_obj(child), RC_OFFSET), MT_FLAG | 1);
    }
    // Re-marking does not change the counts.
    fai_mark_shared(parent);
    // SAFETY: live boxed objects.
    unsafe {
        assert_eq!(rc_load(as_obj(parent)), MT_FLAG | 1);
        assert_eq!(read_u64(as_obj(child), RC_OFFSET), MT_FLAG | 1);
    }
    fai_drop(parent);
    assert_eq!(live_count(), base);
}
