//! Process-wide backing counters around worker exit, transfer and bounded
//! windows of indexed headers. No compiler libraries participate in these tests.

#![cfg(any(debug_assertions, feature = "allocation-stats"))]

use std::sync::{Barrier, Mutex};

use fai_runtime::{self as rt, allocation_stats as storage};

static LOCK: Mutex<()> = Mutex::new(());

fn array(length: i64) -> rt::Value {
    rt::fai_array_repeat(rt::make_int(length), rt::make_int(7))
}

fn empty() {
    assert_eq!(storage::current(), storage::Storage::default());
    assert_eq!((rt::live_count(), rt::live_bytes()), (0, 0));
}

fn concurrent(iterations: usize) {
    const WORKERS: usize = 4;
    let start = Barrier::new(WORKERS);
    rt::reset_allocations();
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| {
                start.wait();
                for _ in 0..iterations {
                    rt::fai_drop(array(4096));
                }
            });
        }
    });
    empty();
    let peak = storage::peak_bytes();
    assert!(peak > 0 && peak <= WORKERS as i64 * (4096 * 8 + 64), "{peak}");
}

#[test]
fn fixed_concurrency_keeps_mapping_retention_bounded() {
    let _guard = LOCK.lock().unwrap();
    concurrent(12);
    concurrent(12_000);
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
