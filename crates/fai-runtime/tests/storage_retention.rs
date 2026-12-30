//! Process-wide backing counters around worker exit, transfer and bounded
//! windows of indexed headers. No compiler libraries participate in these tests.

#![cfg(any(debug_assertions, feature = "allocation-stats"))]

use std::sync::{Barrier, Mutex};

use fai_runtime::{self as rt, allocation_stats as storage};

static LOCK: Mutex<()> = Mutex::new(());

// Multiple huge pages and a partial last page, including both 32-byte prefixes.
const LARGE_LENGTH: i64 = 1024 * 1024 + 1;
const LARGE_MAPPING: i64 = 8 * LARGE_LENGTH + 64;

fn array(length: i64) -> rt::Value {
    rt::fai_array_repeat(rt::make_int(length), rt::make_int(7))
}

fn empty() {
    assert_eq!(storage::current(), storage::Storage::default());
    assert_eq!((rt::live_count(), rt::live_bytes()), (0, 0));
}

fn concurrent(length: i64, iterations: usize) {
    const WORKERS: usize = 4;
    let start = Barrier::new(WORKERS);
    rt::reset_allocations();
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| {
                start.wait();
                for _ in 0..iterations {
                    rt::fai_drop(array(length));
                }
            });
        }
    });
    empty();
    let peak = storage::peak_bytes();
    let mapped = length * 8 + 64;
    assert!((mapped..=WORKERS as i64 * mapped).contains(&peak), "{peak}");
}

#[test]
fn fixed_concurrency_keeps_mapping_retention_bounded() {
    let _guard = LOCK.lock().unwrap();
    concurrent(4096, 12);
    concurrent(4096, 12_000);
}

#[test]
fn concurrent_multi_megabyte_buffers_release_their_complete_mappings() {
    let _guard = LOCK.lock().unwrap();
    concurrent(LARGE_LENGTH, 1);
    concurrent(LARGE_LENGTH, 16);
}

fn transfer(length: i64) -> storage::Storage {
    let _guard = LOCK.lock().unwrap();
    empty();
    let value = std::thread::spawn(move || rt::fai_mark_shared(array(length))).join().unwrap();
    let retained = storage::current();
    std::thread::spawn(move || rt::fai_drop(value)).join().unwrap();
    empty();
    retained
}

#[test]
fn a_transferred_cell_retains_its_slab_until_the_receiver_releases_it() {
    let retained = transfer(32);
    assert_eq!(retained.slab_bytes, 64 * 1024);
    assert_eq!(retained.total(), retained.slab_bytes);
}

#[test]
fn a_transferred_large_array_retains_only_its_mapping() {
    let retained = transfer(4096);
    assert_eq!(retained.mapped_bytes, 4096 * 8 + 64);
    assert_eq!(retained.total(), retained.mapped_bytes);
}

#[test]
fn a_worker_reuses_compatible_reservations_until_quiescence() {
    let _guard = LOCK.lock().unwrap();
    empty();
    rt::reset_allocations();
    let (send, receive) = std::sync::mpsc::channel();
    let result = rt::block_on_cancellable(
        Box::new(move || {
            let first = array(2048);
            rt::fai_drop(first);
            let idle = storage::current().mapped_bytes;
            let next = array(2304);
            let same = first == next;
            let other = array(2304);
            let separate = other != next;
            let len = rt::read_int(rt::fai_array_length_borrowed(next));
            rt::fai_drop(next);
            rt::fai_drop(other);
            send.send((idle, same, separate, len, storage::current().mapped_bytes)).unwrap();
            rt::FAI_UNIT
        }),
        None,
    );
    assert_eq!(result, rt::FAI_UNIT);
    assert_eq!(receive.recv().unwrap(), (20 * 1024, true, true, 2304, 40 * 1024));
    empty();
}

#[test]
fn worker_spares_stay_bounded_as_the_live_width_changes() {
    let _guard = LOCK.lock().unwrap();
    empty();
    let result = rt::block_on_cancellable(
        Box::new(|| {
            let lengths = [2048, 2560, 3072, 3584];
            for i in 0..1024 {
                let n = lengths[i % lengths.len()];
                let a = array(n);
                let b = array(n + 10);
                let c = array(n + 20);
                rt::fai_drop(a);
                rt::fai_drop(b);
                rt::fai_drop(c);
            }
            rt::make_int(storage::current().mapped_bytes)
        }),
        None,
    );
    assert_eq!(rt::read_int(result), 2 * (20 + 24 + 28 + 32) * 1024);
    rt::fai_drop(result);
    empty();
}

#[test]
fn an_escaped_array_keeps_only_its_own_region() {
    let _guard = LOCK.lock().unwrap();
    empty();
    let result = rt::block_on_cancellable(
        Box::new(|| {
            let held = array(2048);
            rt::fai_drop(array(2048));
            rt::fai_drop(array(2560));
            rt::fai_mark_shared(held)
        }),
        None,
    );
    assert_eq!(storage::current().mapped_bytes, 20 * 1024);
    assert_eq!(rt::read_int(rt::fai_array_length_borrowed(result)), 2048);
    std::thread::spawn(move || rt::fai_drop(result)).join().unwrap();
    empty();
}

#[test]
fn a_smaller_reuse_preserves_the_mapping_size_through_transfer() {
    let _guard = LOCK.lock().unwrap();
    empty();
    let (send, receive) = std::sync::mpsc::channel();
    let held = rt::block_on_cancellable(
        Box::new(move || {
            let first = array(2560);
            rt::fai_drop(first);
            let reused = array(2048);
            send.send(first == reused).unwrap();
            rt::fai_mark_shared(reused)
        }),
        None,
    );
    assert!(receive.recv().unwrap());
    assert_eq!(storage::current().mapped_bytes, 24 * 1024);
    assert_eq!(rt::read_int(rt::fai_array_length_borrowed(held)), 2048);
    std::thread::spawn(move || rt::fai_drop(held)).join().unwrap();
    empty();
}

#[test]
fn an_oversized_reservation_is_released_during_the_task() {
    let _guard = LOCK.lock().unwrap();
    empty();
    let result = rt::block_on_cancellable(
        Box::new(|| {
            rt::fai_drop(array(4096));
            rt::make_int(storage::current().mapped_bytes)
        }),
        None,
    );
    assert_eq!(rt::read_int(result), 0);
    rt::fai_drop(result);
    empty();
}

#[test]
fn alternating_sizes_keep_only_the_last_cacheable_class_during_the_task() {
    let _guard = LOCK.lock().unwrap();
    empty();
    rt::reset_allocations();
    let (tx, rx) = std::sync::mpsc::channel();
    let result = rt::block_on_cancellable(
        Box::new(move || {
            // 4,088 slots plus both prefixes fill exactly 32 KiB.
            for _ in 0..8 {
                rt::fai_drop(array(4088));
                rt::fai_drop(array(LARGE_LENGTH));
                tx.send(storage::current().mapped_bytes).unwrap();
                rt::fai_drop(array(4089));
                tx.send(storage::current().mapped_bytes).unwrap();
            }
            rt::FAI_UNIT
        }),
        None,
    );
    assert_eq!(result, rt::FAI_UNIT);
    assert_eq!(rx.into_iter().collect::<Vec<_>>(), [32 * 1024; 16]);
    assert_eq!(storage::peak_bytes(), LARGE_MAPPING + 32 * 1024);
    empty();
}

#[test]
fn a_large_string_and_its_independent_bytes_release_one_mapping_at_a_time() {
    let _guard = LOCK.lock().unwrap();
    empty();
    let text = rt::make_str(&"x".repeat((8 * LARGE_LENGTH) as usize));
    let bytes = rt::fai_bytes_from_string(rt::fai_dup(text));
    assert_eq!(storage::current().mapped_bytes, 2 * LARGE_MAPPING);
    rt::fai_drop(text);
    assert_eq!(storage::current().mapped_bytes, LARGE_MAPPING);
    assert_eq!(rt::read_int(rt::fai_bytes_length(bytes)), 8 * LARGE_LENGTH);
    empty();
}

#[test]
fn a_live_large_mapping_survives_quiescence_until_its_last_remote_drop() {
    let _guard = LOCK.lock().unwrap();
    empty();
    let held = rt::block_on_cancellable(
        Box::new(|| {
            let held = array(LARGE_LENGTH);
            rt::fai_drop(array(2048));
            rt::fai_mark_shared(held)
        }),
        None,
    );
    assert_eq!(storage::current().mapped_bytes, LARGE_MAPPING);
    let other = rt::fai_dup(held);
    rt::fai_drop(held);
    std::thread::spawn(move || {
        assert_eq!(storage::current().mapped_bytes, LARGE_MAPPING);
        let last = rt::fai_array_get(other, rt::make_int(LARGE_LENGTH - 1));
        assert_eq!(rt::read_int(last), 7);
        rt::fai_drop(last);
        empty();
    })
    .join()
    .unwrap();
    empty();
}

fn headers(size: i64) {
    let _guard = LOCK.lock().unwrap();
    let observe = |rounds| {
        empty();
        let result = std::thread::spawn(move || {
            let text = format!("Cookie: {}\r\n", "x".repeat(size as usize));
            let mut retained = [rt::FAI_UNIT; 4];
            rt::reset_allocations();
            for i in 0..rounds {
                let index = [0, 6, 8, 8 + size]
                    .into_iter()
                    .fold(rt::fai_array_with_capacity(rt::make_int(8)), |a, n| {
                        rt::fai_array_push(a, rt::make_int(n))
                    });
                let result = rt::fai_text_pairs_from_ranges(rt::make_str(&text), index);
                assert_eq!(rt::data_tag_of(result), 0);
                let table = rt::fai_data_field(result, 0);
                rt::fai_drop(result);
                rt::fai_drop(std::mem::replace(&mut retained[i % 4], table));
            }
            for table in retained {
                let found = rt::fai_text_pairs_get(table, rt::make_str("cookie"));
                assert_eq!(rt::data_tag_of(found), 1);
                let field = rt::fai_data_field(found, 0);
                rt::fai_drop(found);
                assert_eq!(rt::read_int(rt::fai_string_length(field)), size);
            }
            assert_eq!((rt::live_count(), rt::live_bytes()), (0, 0));
            let storage = storage::current();
            assert_eq!((storage.system_bytes, storage.mapped_bytes), (0, 0));
            (rt::peak_live_bytes(), storage::peak_bytes(), storage)
        })
        .join()
        .unwrap();
        empty();
        result
    };
    let short = observe(12);
    assert!(short.0 >= 4 * size && short.0 < 20 * size + 100_000, "{short:?}");
    assert_eq!(short, observe(1200));
}

#[test]
fn retained_system_sized_headers_use_bounded_storage() {
    headers(8192);
}

#[test]
fn retained_mapped_headers_release_all_mappings() {
    headers(32768);
}
