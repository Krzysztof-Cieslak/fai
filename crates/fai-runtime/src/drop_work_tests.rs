//! Direct release, initialized-prefix and LIFO invariants of the destruction worklist.

use super::{DROP_INLINE, DropWork};
use std::cell::Cell;

thread_local! {
    static INITIALIZATIONS: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn note_initialization() {
    INITIALIZATIONS.set(INITIALIZATIONS.get() + 1);
}

/// Exclude initialization during construction or publication from the count.
#[track_caller]
fn assert_direct(make: impl FnOnce() -> crate::Value) {
    let _guard = crate::tests::lock();
    let before = (crate::live_count(), crate::live_bytes());
    let value = make();
    assert!(crate::is_boxed(value));
    let initializations = INITIALIZATIONS.get();
    crate::fai_drop(value);
    assert_eq!((crate::live_count(), crate::live_bytes()), before);
    assert_eq!(INITIALIZATIONS.get(), initializations, "unexpected destruction worklist");
}

#[test]
fn inline_string_needs_no_worklist() {
    assert_direct(|| crate::make_str("hello"));
}

#[test]
fn unicode_string_needs_no_worklist() {
    assert_direct(|| crate::make_str("世界"));
}

#[test]
fn mapped_bytes_need_no_worklist() {
    assert_direct(|| crate::make_bytes(&vec![0xff; 64 * 1024]));
}

#[test]
fn boxed_integer_needs_no_worklist() {
    assert_direct(|| crate::fai_box_int(i64::MAX));
}

#[test]
fn boxed_float_needs_no_worklist() {
    assert_direct(|| crate::fai_box_float(0));
}

#[test]
fn raw_float_array_needs_no_worklist() {
    assert_direct(|| crate::fai_array_repeat(crate::imm_int(256), crate::fai_box_float(0)));
}

#[test]
fn empty_array_does_not_visit_spare_capacity() {
    assert_direct(|| crate::fai_array_with_capacity(crate::imm_int(256)));
}

#[test]
fn immediate_array_needs_no_worklist_even_after_publication() {
    assert_direct(|| {
        crate::fai_mark_shared(crate::fai_array_repeat(crate::imm_int(1024), crate::imm_int(-1)))
    });
}

#[test]
fn a_closure_with_only_immediate_captures_needs_no_worklist() {
    unsafe extern "C" fn body(_: *const i64, _: *const i64) -> crate::Value {
        crate::FAI_UNIT
    }
    assert_direct(|| {
        let captures = [crate::FAI_UNIT, crate::imm_int(42)];
        // SAFETY: the captures are initialized immediate slots and body has the closure ABI.
        unsafe { crate::fai_make_closure(body as *const u8, 1, 2, captures.as_ptr()) }
    });
}

#[test]
fn a_string_view_still_releases_its_base() {
    let _guard = crate::tests::lock();
    let before = (crate::live_count(), crate::live_bytes());
    let base = crate::make_str(&"a".repeat(128));
    let slice = crate::fai_string_take(crate::imm_int(64), crate::fai_dup(base));
    // SAFETY: take returned a live String whose base is still retained.
    assert!(unsafe { crate::is_string_slice(slice) });
    crate::fai_drop(slice);
    assert_eq!(crate::read_string(base), vec![b'a'; 128]);
    crate::fai_drop(base);
    assert_eq!((crate::live_count(), crate::live_bytes()), before);
}

#[test]
fn a_full_width_compact_cell_follows_its_last_uniform_child() {
    assert_direct(|| {
        let mut fields = [crate::FAI_UNIT; 15];
        fields[7] = 0;
        fields[14] = crate::make_str("last");
        let desc = crate::intern_data_descriptor(1 << 7);
        // SAFETY: the raw zero is a Float, and the last uniform slot owns the string.
        unsafe { crate::fai_make_data_scalar(desc, 2047, 15, fields.as_ptr()) }
    });
}

#[test]
fn a_compact_reset_releases_uniform_children_in_reverse_without_a_worklist() {
    let _guard = crate::tests::lock();
    let before = (crate::live_count(), crate::live_bytes());
    let first = crate::fai_box_int(i64::MIN);
    let last = crate::fai_box_int(i64::MAX);
    let fields = [first, 0, crate::FAI_UNIT, last];
    let desc = crate::intern_data_descriptor(2);
    // SAFETY: the second slot is raw Float zero, the others transfer uniform values.
    let parent = unsafe { crate::fai_make_data_scalar(desc, 1, 4, fields.as_ptr()) };
    let initializations = INITIALIZATIONS.get();
    let token = crate::fai_drop_reuse(parent);
    assert_eq!(token, parent);
    assert_eq!(INITIALIZATIONS.get(), initializations);
    // The LIFO free list exposes the order in which these equal-sized cells died.
    let a = crate::fai_box_int(i64::MIN);
    let b = crate::fai_box_int(i64::MAX);
    assert_eq!((a, b), (first, last));
    crate::fai_free_reuse(token);
    crate::fai_drop(a);
    crate::fai_drop(b);
    assert_eq!((crate::live_count(), crate::live_bytes()), before);
}

#[test]
fn repeated_children_need_no_worklist_when_only_the_last_reference_dies() {
    assert_direct(|| {
        let child = crate::make_str("a shared field");
        let fields = [crate::fai_dup(child), crate::fai_dup(child), child];
        // SAFETY: all three slots transfer a reference to the same String.
        unsafe { crate::fai_make_data(0, 3, fields.as_ptr()) }
    });
}

#[test]
fn a_pair_with_two_references_to_one_child_releases_directly() {
    assert_direct(|| {
        let text = crate::make_str("both fields");
        let fields = [crate::fai_dup(text), text];
        // SAFETY: both slots transfer an owned reference to the same child.
        unsafe { crate::fai_make_data(0, 2, fields.as_ptr()) }
    });
}

#[test]
fn published_siblings_that_survive_need_no_worklist() {
    let _guard = crate::tests::lock();
    let before = (crate::live_count(), crate::live_bytes());
    let a = crate::make_str("one");
    let b = crate::make_str("two");
    let fields = [crate::fai_dup(a), crate::fai_dup(b)];
    // SAFETY: both fields transfer one owned reference.
    let parent = unsafe { crate::fai_make_data(0, 2, fields.as_ptr()) };
    crate::fai_mark_shared(parent);
    let count = INITIALIZATIONS.get();
    crate::fai_drop(parent);
    assert_eq!(INITIALIZATIONS.get(), count);
    assert_eq!(crate::read_string(a), b"one");
    assert_eq!(crate::read_string(b), b"two");
    crate::fai_drop(a);
    crate::fai_drop(b);
    assert_eq!((crate::live_count(), crate::live_bytes()), before);
}

#[test]
fn a_partially_released_branch_visits_the_dead_child_before_the_untouched_prefix() {
    let _guard = crate::tests::lock();
    let before = (crate::live_count(), crate::live_bytes());
    let first = crate::fai_box_int(i64::MIN);
    let last = crate::fai_box_int(i64::MAX);
    let alias = crate::make_str("held");
    let fields = [first, 0, crate::FAI_UNIT, last, crate::fai_dup(alias)];
    let desc = crate::intern_data_descriptor(2);
    // SAFETY: only the second field is raw Float zero. The other slots
    // transfer one owned reference or an immediate.
    let cell = unsafe { crate::fai_make_data_scalar(desc, 1, 5, fields.as_ptr()) };
    crate::fai_drop(cell);
    // The same-size pool is LIFO: the first child must have died last.
    let a = crate::fai_box_int(i64::MIN);
    let b = crate::fai_box_int(i64::MAX);
    assert_eq!((a, b), (first, last));
    assert_eq!(crate::read_string(alias), b"held");
    crate::fai_drop(alias);
    crate::fai_drop(a);
    crate::fai_drop(b);
    assert_eq!((crate::live_count(), crate::live_bytes()), before);
}

#[test]
fn deep_pending_siblings_drain_iteratively_through_spilled_storage() {
    let _guard = crate::tests::lock();
    let before = (crate::live_count(), crate::live_bytes());
    let leaf = crate::make_str("shared prefix");
    let mut root = crate::make_bytes(b"last");
    for _ in 0..4096 {
        let children = [crate::fai_dup(leaf), root];
        // SAFETY: each parent takes both its leaf reference and the old root.
        root = unsafe { crate::fai_make_data(0, 2, children.as_ptr()) };
    }
    crate::fai_drop(root);
    assert_eq!(crate::read_string(leaf), b"shared prefix");
    crate::fai_drop(leaf);
    assert_eq!((crate::live_count(), crate::live_bytes()), before);
}

fn with_permanent_heads(mut tail: crate::Value) -> crate::Value {
    let entry = (&raw const crate::FAI_INT_SUB_CLOSURE) as usize as crate::Value;
    for _ in 0..4096 {
        // SAFETY: each cell owns a permanent function and the previous tail.
        tail = unsafe { crate::fai_make_data(1, 2, [entry, tail].as_ptr()) };
    }
    tail
}

#[test]
fn releasing_a_chain_with_permanent_entries_keeps_its_work_inline() {
    let _guard = crate::tests::lock();
    let before = (crate::live_count(), crate::live_bytes());
    let mut work = DropWork::new();
    work.push(with_permanent_heads(crate::make_str("last")));
    crate::drain(&mut work);
    assert_eq!((crate::live_count(), crate::live_bytes()), before);
    assert_eq!(work.spill.capacity(), 0);
}

#[test]
fn pending_entries_can_fill_existing_spill_space_before_the_next_growth_check() {
    let _guard = crate::tests::lock();
    let before = (crate::live_count(), crate::live_bytes());
    let mut work = DropWork::new();
    work.spill.reserve_exact(8);
    let capacity = work.spill.capacity();
    let root = with_permanent_heads(crate::FAI_UNIT);
    // SAFETY: this walk owns the only reference. After its decrement the
    // dead root transfers all unprocessed children to the worklist.
    unsafe {
        let p = crate::as_obj(root);
        assert!(crate::rc_dec_is_dead(p));
        crate::release_queued(p, &mut work);
    }
    let pending = work.depth();
    crate::drain(&mut work);
    assert_eq!((crate::live_count(), crate::live_bytes()), before);
    assert_eq!(work.spill.capacity(), capacity);
    assert_eq!(pending, DROP_INLINE + capacity);
}

#[track_caller]
fn publish_chain(spill: usize) {
    let _guard = crate::tests::lock();
    let before = (crate::live_count(), crate::live_bytes());
    let leaf = crate::make_str("retained");
    let root = with_permanent_heads(crate::fai_dup(leaf));
    let mut work = DropWork::new();
    work.spill.reserve_exact(spill);
    let capacity = work.spill.capacity();
    let sibling = crate::make_str("pending");
    if capacity > 0 {
        for _ in 0..DROP_INLINE + capacity - 1 {
            work.push(sibling);
        }
    }
    // SAFETY: the root and sibling keep every queued child alive during publication.
    unsafe {
        crate::mark_shared_one(crate::as_obj(root), &mut work);
        while let Some(value) = work.pop() {
            crate::mark_shared_one(crate::as_obj(value), &mut work);
        }
        assert_ne!(crate::header_word(crate::as_obj(leaf)) & crate::MT_FLAG, 0);
    }
    crate::fai_drop(sibling);
    crate::fai_drop(root);
    assert_eq!(crate::read_string(leaf), b"retained");
    crate::fai_drop(leaf);
    assert_eq!((crate::live_count(), crate::live_bytes()), before);
    assert_eq!(work.spill.capacity(), capacity);
}

#[test]
fn publishing_a_chain_with_permanent_entries_keeps_its_work_inline() {
    publish_chain(0);
}

#[test]
fn publishing_a_chain_uses_the_last_existing_spill_slot_for_the_successor() {
    publish_chain(8);
}

#[test]
fn a_deep_chain_still_releases_each_counted_shared_sibling() {
    let _guard = crate::tests::lock();
    let before = (crate::live_count(), crate::live_bytes());
    let leaf = crate::fai_mark_shared(crate::make_str("shared"));
    let mut root = crate::FAI_UNIT;
    for _ in 0..4 * DROP_INLINE {
        let fields = [crate::fai_dup(leaf), root];
        // SAFETY: both initialized words transfer an owner or an immediate.
        root = unsafe { crate::fai_make_data(1, 2, fields.as_ptr()) };
    }
    crate::fai_drop(root);
    assert_eq!(crate::read_string(leaf), b"shared");
    crate::fai_drop(leaf);
    assert_eq!((crate::live_count(), crate::live_bytes()), before);
}

#[test]
fn a_compact_chain_ending_in_bytes_needs_no_worklist() {
    assert_direct(|| {
        let mut child = crate::make_bytes(b"last");
        for _ in 0..2048 {
            // SAFETY: the sole owned child transfers to this wrapper.
            child = unsafe { crate::fai_make_data(0, 1, [child].as_ptr()) };
        }
        child
    });
}

#[test]
fn empty_worklist_reads_no_slot() {
    assert_eq!(DropWork::new().pop(), None);
}

#[test]
fn one_element_initializes_only_its_live_slot() {
    let mut work = DropWork::new();
    work.push(i64::MIN);
    assert_eq!(work.pop(), Some(i64::MIN));
    assert_eq!(work.pop(), None);
}

#[test]
fn full_inline_prefix_is_lifo() {
    let mut work = DropWork::new();
    for i in 0..DROP_INLINE {
        work.push(i as i64);
    }
    assert!(work.spill.is_empty());
    let values: Vec<_> = std::iter::from_fn(|| work.pop()).collect();
    assert_eq!(values, (0..DROP_INLINE as i64).rev().collect::<Vec<_>>());
}

#[test]
fn spilled_entries_pop_before_inline_entries() {
    let mut work = DropWork::new();
    for i in 0..DROP_INLINE + 3 {
        work.push(i as i64);
    }
    assert_eq!(work.spill.len(), 3);
    let values: Vec<_> = std::iter::from_fn(|| work.pop()).collect();
    assert_eq!(values, (0..(DROP_INLINE + 3) as i64).rev().collect::<Vec<_>>());
}

#[test]
fn popped_slots_are_reinitialized_before_reuse() {
    let mut work = DropWork::new();
    for value in [0, -1, i64::MAX, i64::MIN] {
        work.push(value);
        assert_eq!(work.pop(), Some(value));
        assert_eq!(work.pop(), None);
    }
}

#[test]
fn alternating_at_the_spill_boundary_preserves_order() {
    let mut work = DropWork::new();
    for i in 0..DROP_INLINE {
        work.push(i as i64);
    }
    work.push(100);
    assert_eq!(work.pop(), Some(100));
    assert_eq!(work.pop(), Some((DROP_INLINE - 1) as i64));
    work.push(101);
    work.push(102);
    assert_eq!(work.pop(), Some(102));
    assert_eq!(work.pop(), Some(101));
    assert_eq!(work.pop(), Some((DROP_INLINE - 2) as i64));
}

mod proptests {
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn compact_release_respects_scalar_slots_and_aliases(
            words in prop::collection::vec(any::<i64>(), 1..=15),
            bitmap in any::<u8>(),
            aliases in any::<u16>(),
            published in any::<bool>(),
            reset in any::<bool>(),
        ) {
            let _guard = crate::tests::lock();
            let before = (crate::live_count(), crate::live_bytes());
            let scalars = u64::from(bitmap);
            let mut fields = Vec::new();
            let mut retained = Vec::new();
            for (i, &word) in words.iter().enumerate() {
                if scalars & (1 << i) != 0 {
                    fields.push(word);
                } else {
                    let v = crate::fai_box_int(word);
                    fields.push(v);
                    if aliases & (1 << i) != 0 {
                        retained.push((crate::fai_dup(v), word));
                    }
                }
            }
            let desc = crate::intern_data_descriptor(scalars);
            // SAFETY: the bitmap exactly identifies raw slots. Every other slot
            // transfers one owned integer in its uniform representation.
            let cell = unsafe {
                crate::fai_make_data_scalar(desc, 0, fields.len() as i64, fields.as_ptr())
            };
            if published {
                crate::fai_mark_shared(cell);
            }
            if reset {
                let token = crate::fai_drop_reuse(cell);
                prop_assert_eq!(token, cell);
                crate::fai_free_reuse(token);
            } else {
                crate::fai_drop(cell);
            }
            for (v, word) in retained {
                prop_assert_eq!(crate::read_int(v), word);
                crate::fai_drop(v);
            }
            prop_assert_eq!((crate::live_count(), crate::live_bytes()), before);
        }

        #[test]
        fn arbitrary_push_pop_matches_vec(ops in prop::collection::vec(prop::option::of(any::<i64>()), 0..256)) {
            let mut work = super::DropWork::new();
            let mut model = Vec::new();
            for operation in ops {
                if let Some(value) = operation {
                    work.push(value);
                    model.push(value);
                } else {
                    prop_assert_eq!(work.pop(), model.pop());
                }
            }
            let rest: Vec<_> = std::iter::from_fn(|| work.pop()).collect();
            model.reverse();
            prop_assert_eq!(rest, model);
        }
    }
}
