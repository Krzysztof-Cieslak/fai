//! The shared source stays immutable. Copies own every reference they retain.
use super::{BUDGET, COPIES, WIDTH, handlers, snapshot};
use crate::*;

fn image(value: Value) -> Value {
    let mut budget = BUDGET;
    fai_mark_shared(snapshot(value, &mut budget, 0))
}

fn data(tag: i64, fields: &[Value]) -> Value {
    // SAFETY: all fields transfer one uniform owner.
    unsafe { fai_make_data(tag, fields.len() as i64, fields.as_ptr()) }
}

unsafe extern "C" fn capture(env: *const Value, arg: *const Value) -> Value {
    // SAFETY: exactly one captured field and one owned argument.
    unsafe {
        fai_drop(*arg);
        fai_dup(*env)
    }
}

unsafe extern "C" fn route(_env: *const Value, argv: *const Value) -> Value {
    // SAFETY: two owned arguments, a saved route and a new request.
    unsafe {
        fai_drop(*argv.add(1));
        *argv
    }
}

#[test]
fn a_returned_capture_outlives_the_handler() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let name = make_string("case α".as_bytes());
    // SAFETY: the unary closure takes the only owner of the name.
    let f = fai_mark_shared(unsafe { fai_make_closure(capture as *const u8, 1, 1, &name) });
    let local = image(f);
    assert_ne!(f, local);
    fai_drop(f);
    // SAFETY: the saved closure and argument transfer to its call.
    let result = unsafe { fai_apply_one(local, make_bytes(b"request")) };
    assert_eq!(read_string(result), "case α".as_bytes());
    fai_drop(result);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn a_saved_partial_argument_keeps_its_original_arity() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    // SAFETY: no captured values, two argument positions.
    let f = unsafe { fai_make_closure(route as *const u8, 2, 0, std::ptr::null()) };
    // SAFETY: this call provides only the route, producing a partial.
    let partial = fai_mark_shared(unsafe { fai_apply_one(f, make_string(b"saved")) });
    let other = image(partial);
    assert_ne!(other, partial);
    fai_drop(partial);
    // SAFETY: the new argument saturates the copied partial.
    let name = unsafe { fai_apply_one(other, make_bytes(b"incoming")) };
    assert_eq!(read_string(name), b"saved");
    fai_drop(name);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn native_handles_keep_their_resource_identity() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let channel = scheduler::fai_channel(imm_int(1));
    let source = fai_mark_shared(data(1, &[channel, fai_dup(channel)]));
    let replica = image(source);
    assert_ne!(source, replica);
    let a = fai_data_field(replica, 0);
    let z = fai_data_field(replica, 1);
    assert_eq!(channel, a);
    assert_eq!(channel, z);
    fai_drop(source);
    fai_drop(replica);
    fai_drop(a);
    fai_drop(z);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn float_arrays_never_enter_the_pointer_walk() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let bits = 0x7ff8_0000_0000_0072;
    let source =
        fai_mark_shared(fai_array_push(fai_array_with_capacity(imm_int(1)), fai_box_float(bits)));
    let copy = image(source);
    assert_eq!(source, copy);
    fai_drop(source);
    let actual = fai_array_get(copy, imm_int(0));
    assert_eq!(fai_equal(actual, fai_box_float(bits)), from_bool(true));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn a_mixed_scalar_record_is_retained_without_reading_raw_bits_as_owners() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let values = [0x7ff8_0000_0000_0002, make_string(b"sample")];
    // SAFETY: the descriptor marks the first slot raw; the second owner transfers.
    let original = fai_mark_shared(unsafe {
        fai_make_data_scalar(intern_data_descriptor(1), 2047, 2, values.as_ptr())
    });
    let copy = image(original);
    assert_eq!(original, copy);
    fai_drop(original);
    assert_eq!(fai_equal(fai_data_field(copy, 0), fai_box_float(values[0])), from_bool(true));
    fai_drop(copy);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn a_large_original_string_and_its_view_stay_valid() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let original = make_string(&[b'x'; 128]);
    let view = fai_string_substring(imm_int(16), imm_int(64), fai_dup(original));
    let pair = fai_mark_shared(data(2, &[original, view]));
    let copy = image(pair);
    fai_drop(pair);
    let a = fai_data_field(copy, 0);
    let b = fai_data_field(copy, 1);
    fai_drop(copy);
    assert_eq!(original, a);
    assert_eq!(view, b);
    fai_drop(a);
    assert_eq!(read_string(b), vec![b'x'; 64]);
    fai_drop(b);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn distinct_worker_copies_can_return_the_same_shared_resource() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let handle = scheduler::fai_channel(imm_int(1));
    // SAFETY: the closure retains the only reference at construction.
    let original =
        fai_mark_shared(unsafe { fai_make_closure(capture as *const u8, 1, 1, &handle) });
    let workers = std::thread::scope(|scope| {
        let mut children = Vec::new();
        for _ in 0..8 {
            children.push(scope.spawn(move || {
                let local = image(original);
                for i in 0..512 {
                    // SAFETY: the call owns a unary function and a uniform argument.
                    let resource = unsafe { fai_apply_one(fai_dup(local), imm_int(i)) };
                    assert_eq!(resource, handle);
                    fai_drop(resource);
                }
                local
            }));
        }
        children.into_iter().map(|child| child.join().unwrap()).collect::<Vec<_>>()
    });
    fai_drop(original);
    for (i, worker) in workers.iter().enumerate() {
        assert!(!workers[..i].contains(worker));
        // SAFETY: the returned shared closure carries a live unary entry.
        let result = unsafe { fai_apply_one(*worker, FAI_UNIT) };
        assert_eq!(result, handle);
        fai_drop(result);
    }
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn a_wide_capture_retains_ordinary_storage() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let source =
        fai_mark_shared(fai_array_repeat(imm_int((WIDTH + 1) as i64), make_string(b"wide")));
    let copy = image(source);
    assert_eq!(source, copy);
    fai_drop(source);
    assert_eq!(
        fai_equal(fai_array_get(copy, imm_int(WIDTH as i64)), make_string(b"wide")),
        from_bool(true)
    );
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn the_copy_budget_bounds_a_branching_graph_of_aliases() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let mut source = make_string(b"leaf");
    for _ in 0..64 {
        source = data(0, &[source, fai_dup(source)]);
    }
    source = fai_mark_shared(source);
    let before = live_count();
    let copy = image(source);
    assert_ne!(source, copy);
    assert!(live_count() - before <= (BUDGET / 8) as i64);
    fai_drop(source);
    let mut next = copy;
    for _ in 0..64 {
        let child = fai_data_field(next, 0);
        fai_drop(next);
        next = child;
    }
    assert_eq!(read_string(next), b"leaf");
    fai_drop(next);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn the_source_survives_a_copied_array_update() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let source = fai_mark_shared(fai_array_repeat(imm_int(WIDTH as i64), make_string(b"first")));
    let copy = image(source);
    assert_ne!(source, copy);
    let edited = fai_array_set(copy, imm_int(0), make_string(b"changed"));
    assert_eq!(
        fai_equal(fai_array_get(source, imm_int(0)), make_string(b"first")),
        from_bool(true)
    );
    assert_eq!(
        fai_equal(fai_array_get(edited, imm_int(0)), make_string(b"changed")),
        from_bool(true)
    );
    assert_eq!((live_count(), live_bytes()), base);
}

mod proptests {
    use super::*;
    use proptest::prelude::*;
    proptest! {
        #[test]
        fn data_copies_preserve_structural_operations(
            tag in 0i64..4096,
            n in 1..=WIDTH + 1,
            number in any::<i64>(),
            text in ".{0,40}",
            before in 0..=BUDGET,
        ) {
            let _guard = crate::tests::lock();
            let base = (live_count(), live_bytes());
            let fields = (0..n)
                .map(|i| if i % 2 == 0 { make_string(text.as_bytes()) } else { fai_box_int(number) })
                .collect::<Vec<_>>();
            let source = fai_mark_shared(data(tag, &fields));
            let mut left = before;
            let bytes = live_bytes();
            let copy = fai_mark_shared(snapshot(source, &mut left, 0));
            prop_assert!(left <= before);
            prop_assert!(live_bytes() - bytes <= ((before - left) * 8) as i64);
            prop_assert_eq!(source == copy, n > WIDTH || before < n + 7);
            prop_assert_eq!(fai_equal_borrowed(source, copy), from_bool(true));
            prop_assert_eq!(fai_hash(fai_dup(source)), fai_hash(fai_dup(copy)));
            fai_drop(copy);
            fai_drop(source);
            prop_assert_eq!((live_count(), live_bytes()), base);
        }
    }
}

#[test]
fn the_listener_owns_ordinary_handlers_up_to_the_worker_bound() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let text = make_string(b"response");
    // SAFETY: the unary closure owns its one captured value.
    let original = fai_mark_shared(unsafe { fai_make_closure(capture as *const u8, 1, 1, &text) });
    let copies = fai_mark_shared(handlers(original, usize::MAX));
    assert_eq!(fai_array_length_borrowed(copies), imm_int(COPIES as i64));
    let first = fai_array_get(fai_dup(copies), imm_int(0));
    let final_handler = fai_array_get(copies, imm_int((COPIES - 1) as i64));
    assert_eq!(first, original);
    assert_ne!(first, final_handler);
    // SAFETY: both selected closures own a live environment after the
    // array's release and consume one uniform argument each.
    let one = unsafe { fai_apply_one(first, FAI_UNIT) };
    // SAFETY: same unary entry as the original handler.
    let two = unsafe { fai_apply_one(final_handler, FAI_UNIT) };
    assert_eq!(fai_equal(one, two), from_bool(true));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn a_listener_always_has_a_handler_even_before_workers_start() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let arg = make_string(b"single");
    // SAFETY: the unary closure takes one capture.
    let f = fai_mark_shared(unsafe { fai_make_closure(capture as *const u8, 1, 1, &arg) });
    let stored = handlers(f, 0);
    assert_eq!(fai_array_length_borrowed(stored), imm_int(1));
    let only = fai_array_get(stored, imm_int(0));
    assert_eq!(only, f);
    fai_drop(only);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn unshared_initializers_do_not_need_copies() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let arg = make_string(b"local");
    // SAFETY: the closure owns the supplied field.
    let f = unsafe { fai_make_closure(capture as *const u8, 1, 1, &arg) };
    let array = handlers(f, 8);
    assert_eq!(fai_array_length_borrowed(array), imm_int(1));
    let only = fai_array_get(array, imm_int(0));
    assert_eq!(only, f);
    fai_drop(only);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn a_static_callback_keeps_the_same_function_value() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let static_fn = (&raw const FAI_INT_SUB_CLOSURE) as usize as Value;
    let options = handlers(static_fn, 16);
    assert_eq!(fai_array_length_borrowed(options), imm_int(1));
    let chosen = fai_array_get(options, imm_int(0));
    assert_eq!(static_fn, chosen);
    fai_drop(chosen);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn the_small_text_bound_counts_utf8_bytes() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let bytes = "é".repeat(16);
    let original = fai_mark_shared(make_string(bytes.as_bytes()));
    let mut budget = 8;
    let copied = snapshot(original, &mut budget, 0);
    assert_eq!(budget, 0);
    assert_ne!(original, copied);
    assert_eq!(fai_equal(original, copied), from_bool(true));
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn text_over_the_bound_retains_its_original_owner() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let bytes = "λ".repeat(17);
    let original = fai_mark_shared(make_string(bytes.as_bytes()));
    let mut budget = 8;
    let same = snapshot(original, &mut budget, 0);
    assert_eq!(budget, 8);
    assert_eq!(original, same);
    fai_drop(original);
    fai_drop(same);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn a_wide_closure_keeps_only_its_original_slot() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let fields = [FAI_UNIT; WIDTH + 1];
    // SAFETY: one uniform argument and a valid prefix of owned captures.
    let f = fai_mark_shared(unsafe {
        fai_make_closure(capture as *const u8, 1, fields.len() as u64, fields.as_ptr())
    });
    let array = handlers(f, 16);
    assert_eq!(fai_array_length_borrowed(array), imm_int(1));
    let selected = fai_array_get(array, imm_int(0));
    assert_eq!(selected, f);
    fai_drop(selected);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn the_last_copied_level_retains_the_remaining_tail() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    let mut source = make_string(b"tail");
    for _ in 0..super::DEPTH {
        source = data(1, &[source]);
    }
    let mut a = fai_mark_shared(source);
    let mut b = image(a);
    for _ in 0..super::DEPTH {
        assert_ne!(a, b);
        let next_a = fai_data_field(a, 0);
        let next_b = fai_data_field(b, 0);
        fai_drop(a);
        fai_drop(b);
        a = next_a;
        b = next_b;
    }
    assert_eq!(a, b);
    fai_drop(a);
    assert_eq!(read_string(b), b"tail");
    fai_drop(b);
    assert_eq!((live_count(), live_bytes()), base);
}

#[test]
fn selecting_a_slot_consumes_a_full_width_count() {
    let _guard = crate::tests::lock();
    let base = (live_count(), live_bytes());
    assert_eq!(fai_net_handler_slot(fai_box_int(i64::MAX)), imm_int(0));
    assert_eq!((live_count(), live_bytes()), base);
}
