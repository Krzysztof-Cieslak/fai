//! Allocator-retention space guards, isolated from other runtime test binaries.

use std::sync::{Barrier, Mutex};

use fai_db::{Db, FaiDatabase, Setter};
use fai_runtime::{self as rt, allocation_stats as storage};
use fai_syntax::Symbol;

static LOCK: Mutex<()> = Mutex::new(());

const SOURCE: &str = r#"module Storage
type State = { x : Int, y : Int }
let records n state =
  if n <= 0 then state.x else records (n - 1) { state with x = state.x + 1 }
public recordLoop : Int -> Int
let recordLoop n = records n { x = 0, y = 1 }
let shared n original total =
  if n <= 0 then total else
    let changed = Array.unsafeSet 0 n original
    shared (n - 1) original (total + Array.unsafeGet 0 changed + Array.unsafeGet 0 original)
public sharedLoop : Int -> Int
let sharedLoop n = shared n (Array.repeat 32 1) 0
let buffers n total =
  if n <= 0 then total else
    let buffer = Array.repeat 4096 n
    buffers (n - 1) (total + Array.unsafeGet 4095 buffer)
public bufferLoop : Int -> Int
let bufferLoop n = buffers n 0
let boolBuffers n total =
  if n <= 0 then total else
    let buffer = Array.repeat 4096 false
    boolBuffers (n - 1) (total + (if Array.unsafeGet 4095 buffer then 0 else 1))
public boolBufferLoop : Int -> Int
let boolBufferLoop n = boolBuffers n 0
let initBuffers n total =
  if n <= 0 then total else
    let values = Array.init 64 (fun i -> Int.toString ((i + n) % 10))
    initBuffers (n - 1) (total + String.length (Array.unsafeGet 63 values))
public reservedInitLoop : Int -> Int
let reservedInitLoop n = initBuffers n 0
let append n text = if n <= 0 then text else append (n - 1) (text ++ "ab")
let stringLoops n total =
  if n <= 0 then total else
    let text = append 8 (Int.toString (n % 10))
    stringLoops (n - 1) (total + String.length text)
public stringLoop : Int -> Int
let stringLoop n = stringLoops n 0
let appendBytes n chunk value = if n <= 0 then value else appendBytes (n - 1) chunk (Bytes.concat value chunk)
let byteLoops n chunk total =
  if n <= 0 then total else
    let buffer = appendBytes 32 chunk Bytes.empty
    byteLoops (n - 1) chunk (total + Bytes.length buffer)
public byteLoop : Int -> Int
let byteLoop n = byteLoops n (Bytes.fromList (List.map (fun _ -> 255) (List.range 0 1024))) 0
let byteSliceLoops n bytes total =
  if n <= 0 then total else
    let sliced = Bytes.slice (0 - 9223372036854775807 - 1) 9223372036854775807 bytes
    byteSliceLoops (n - 1) bytes (total + Bytes.length sliced)
public byteSliceLoop : Int -> Int
let byteSliceLoop n = byteSliceLoops n (Bytes.fromList (List.map (fun _ -> 255) (List.range 0 32768))) 0
let byteTextLoop n text =
  if n <= 0 then String.length text
  else
    match Bytes.toString (Bytes.fromString text) with
    | None -> 0 - 1
    | Some restored -> byteTextLoop (n - 1) restored
public byteTextRounds : Int -> Int
let byteTextRounds n = byteTextLoop n (String.join "" (List.map (fun _ -> "text") (List.range 0 8192)))
let byteJoins n chunks total =
  if n <= 0 then total
  else byteJoins (n - 1) chunks (total + Bytes.length (Bytes.concatMany chunks))
public byteJoinLoop : Int -> Int
let byteJoinLoop n =
  let chunk = Bytes.fromList (List.map (fun _ -> 255) (List.range 0 8192))
  byteJoins n [chunk, chunk, chunk, chunk] 0
let emptyStringLoops n total =
  if n <= 0 then total else
    let text = append 8 ""
    emptyStringLoops (n - 1) (total + String.length text)
public emptyStringLoop : Int -> Int
let emptyStringLoop n = emptyStringLoops n 0
let intrinsicLoops n values total =
  if n <= 0 then total else
    let count = List.sum (List.map String.length values)
    intrinsicLoops (n - 1) values (total + count)
public intrinsicLoop : Int -> Int
let intrinsicLoop n = intrinsicLoops n [Int.toString 123, "λ"] 0
let indexLoops n original total =
  if n <= 0 then total else
    let prefix = String.take 9223372036854775807 original
    indexLoops (n - 1) original (total + String.length prefix)
public indexLoop : Int -> Int
let indexLoop n = indexLoops n (Int.toString 123) 0
let sliceLoops n base total =
  if n <= 0 then total else
    let view = String.take 64 base
    sliceLoops (n - 1) base (total + String.length view)
public asciiSliceLoop : Int -> Int
let asciiSliceLoop n = sliceLoops n (append 64 (Int.toString 0)) 0
resultStep : Int -> Int -> Option (Int * Int)
let resultStep n value = if n <= 0 then Some (value, n) else resultStep (n - 1) value
let resultLoops n total =
  if n <= 0 then total else
    let value = match resultStep 0 n with | None -> 0 | Some (a, b) -> a + b
    resultLoops (n - 1) (total + value)
public resultLoop : Int -> Int
let resultLoop n = resultLoops n 0
let concatLoops n chunks total =
  if n <= 0 then total else
    let flat = List.concat chunks
    concatLoops (n - 1) chunks (total + List.sum flat + List.length flat)
public concatLoop : Int -> Int
let concatLoop n = concatLoops n [List.range 0 16, [], List.range 16 32] 0
type Pair = | A String String | B String String
let pairLoops n pair =
  if n <= 0 then
    match pair with
    | A left right -> String.length left + String.length right
    | B left right -> String.length left + String.length right
  else
    match pair with
    | A left right -> pairLoops (n - 1) (B right left)
    | B left right -> pairLoops (n - 1) (A right left)
public branchFieldLoop : Int -> Int
let branchFieldLoop n = pairLoops n (A (Int.toString 123) (Int.toString 4))
let churn n total =
  if n <= 0 then total else
    let size = if n % 3 = 0 then 8 else if n % 3 = 1 then 128 else 4096
    let buffer = Array.repeat size n
    churn (n - 1) (total + Array.unsafeGet (size - 1) buffer)
public churnLoop : Int -> Int
let churnLoop n = churn n 0
public main : Runtime -> Unit
let main runtime = ()
"#;

#[derive(Debug, PartialEq, Eq)]
struct Observation {
    peak_live: i64,
    peak_storage: i64,
    retained: storage::Storage,
}

// Every observing thread is joined while the global test lock is held. Its TLS
// pool therefore finishes releasing slab references before another observation.
fn observe(name: &'static str, iterations: i64, expected: i64) -> Observation {
    assert_eq!(storage::current(), storage::Storage::default());
    let result = std::thread::spawn(move || {
        let mut db = FaiDatabase::new();
        fai_types::std_lib::load_std(&mut db);
        let id = db.add_source("Storage.fai".into(), SOURCE.into());
        let mut program = fai_driver::jit_compile(&db, db.source_file(id).unwrap()).unwrap();
        let function = program.function(Symbol::intern(name)).unwrap();
        let baseline = (rt::live_count(), rt::live_bytes());
        rt::reset_allocations();
        let value = rt::apply(function, &[rt::make_int(iterations)]);
        let actual = rt::read_int(value);
        assert_eq!(actual, expected);
        rt::fai_drop(value);
        assert_eq!((rt::live_count(), rt::live_bytes()), baseline);
        let retained = storage::current();
        assert_eq!(retained.mapped_bytes, 0, "large mappings release at the final drop");
        assert_eq!(retained.system_bytes, 0, "unpooled allocations release at the final drop");
        (actual, rt::peak_live_bytes() - baseline.1, storage::peak_bytes(), retained)
    })
    .join()
    .unwrap();
    assert_eq!(storage::current(), storage::Storage::default(), "thread exit releases slabs");
    let (value, live, peak, retained) = result;
    let bytes = [retained.slab_bytes, retained.mapped_bytes, retained.system_bytes];
    let (measured, actual, peak_live, peak_storage, [slab_bytes, mapped_bytes, system_bytes]) =
        fai_test_cases::value("backingSpace", SOURCE, name, (iterations, value, live, peak, bytes));
    assert_eq!((measured, actual), (iterations, expected));
    assert_eq!((mapped_bytes, system_bytes), (0, 0));
    Observation {
        peak_live,
        peak_storage,
        retained: storage::Storage { slab_bytes, mapped_bytes, system_bytes },
    }
}

#[track_caller]
fn bounded(name: &'static str, expected: impl Fn(i64) -> i64) {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let short = observe(name, 12, expected(12));
    let long = observe(name, 12_000, expected(12_000));
    assert!(short.peak_live > 0 && short.peak_storage >= short.peak_live, "{short:?}");
    assert_eq!(short, long, "fixed state must not accumulate allocator-owned storage");
}

#[test]
fn record_reuse_has_bounded_slab_retention() {
    bounded("recordLoop", |n| n);
}

#[test]
fn alternative_field_transfers_keep_retained_storage_bounded() {
    bounded("branchFieldLoop", |_| 4);
}

#[test]
fn shared_array_copies_have_bounded_slab_retention() {
    bounded("sharedLoop", |n| n * (n + 1) / 2 + n);
}

#[test]
fn large_buffers_release_their_mapping_each_iteration() {
    bounded("bufferLoop", |n| n * (n + 1) / 2);
}

#[test]
fn reference_free_buffers_release_their_mapping_each_iteration() {
    bounded("boolBufferLoop", |n| n);
}

#[test]
fn reserved_boxed_builders_keep_initialized_storage_bounded() {
    bounded("reservedInitLoop", |n| n);
}

#[test]
fn literal_string_loops_keep_fixed_state_storage_bounded() {
    bounded("stringLoop", |n| n * 17);
}

#[test]
fn repeated_byte_growth_releases_large_mappings() {
    bounded("byteLoop", |n| n * 32768);
}

#[test]
fn full_range_byte_slices_keep_storage_bounded() {
    bounded("byteSliceLoop", |n| n * 32768);
}

#[test]
fn byte_text_round_trips_keep_fixed_storage() {
    bounded("byteTextRounds", |_| 32768);
}

#[test]
fn repeated_byte_collection_releases_output_mappings() {
    bounded("byteJoinLoop", |n| n * 32768);
}

#[test]
fn empty_string_startup_keeps_retained_storage_bounded() {
    bounded("emptyStringLoop", |n| n * 16);
}

#[test]
fn synthesized_intrinsics_keep_retained_storage_bounded() {
    bounded("intrinsicLoop", |n| n * 4);
}

#[test]
fn repeated_full_width_string_indices_keep_storage_bounded() {
    bounded("indexLoop", |n| n * 3);
}

#[test]
fn ascii_slice_evidence_keeps_fixed_state_storage_bounded() {
    bounded("asciiSliceLoop", |n| n * 64);
}

#[test]
fn demanded_recursive_results_keep_storage_bounded() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let short = observe("resultLoop", 12, 78);
    let long = observe("resultLoop", 12_000, 72_006_000);
    assert_eq!(short, long);
}

#[test]
fn concatenating_shared_fixed_chunks_keeps_storage_bounded() {
    bounded("concatLoop", |n| n * 528);
}

#[test]
fn bounded_size_churn_does_not_accumulate_storage() {
    bounded("churnLoop", |n| n * (n + 1) / 2);
}

// Keep the native allocator control. The isolated image comparison also
// crosses a compiled ownership boundary before handing storage to a thread.
fn with_array_factory(check: impl Fn(Option<rt::Value>)) {
    check(None);
    if std::env::var_os("FAI_RETAINED_TEST").is_some() {
        let mut db = FaiDatabase::new();
        fai_types::std_lib::load_std(&mut db);
        let source = "module Transfer\npublic create : Int -> Int -> Array Int\nlet create n value = Array.repeat n value\npublic main : Runtime -> Unit\nlet main _ = ()\n";
        let id = db.add_source("Transfer.fai".into(), source.into());
        let mut program = fai_driver::jit_compile(&db, db.source_file(id).unwrap()).unwrap();
        let function = program.function(Symbol::intern("create")).unwrap();
        // The owning program outlives every scoped call to this static closure.
        check(Some(function));
    }
}

fn array(factory: Option<rt::Value>, length: i64, item: i64) -> rt::Value {
    let args = [rt::make_int(length), rt::make_int(item)];
    match factory {
        None => rt::fai_array_repeat(args[0], args[1]),
        Some(function) => rt::apply(rt::fai_dup(function), &args),
    }
}

fn concurrent(iterations: usize, factory: Option<rt::Value>) -> i64 {
    const WORKERS: usize = 4;
    let start = Barrier::new(WORKERS);
    rt::reset_allocations();
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            let start = &start;
            scope.spawn(move || {
                start.wait();
                for _ in 0..iterations {
                    let buffer = array(factory, 4096, 1);
                    rt::fai_drop(buffer);
                }
            });
        }
    });
    assert_eq!(storage::current(), storage::Storage::default());
    assert_eq!(rt::live_count(), 0);
    let peak = storage::peak_bytes();
    assert!(peak > 0 && peak <= WORKERS as i64 * (4096 * 8 + 64), "{peak}");
    peak
}

#[test]
fn fixed_concurrency_keeps_mapping_retention_bounded() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    with_array_factory(|factory| {
        concurrent(12, factory);
        concurrent(12_000, factory);
    });
}

fn transfer(length: i64, factory: Option<rt::Value>) -> storage::Storage {
    assert_eq!(storage::current(), storage::Storage::default());
    let value = std::thread::spawn(move || {
        let value = array(factory, length, 7);
        rt::fai_mark_shared(value)
    })
    .join()
    .unwrap();
    let retained = storage::current();
    assert!(retained.total() > 0, "a live transferred value retains its storage");
    std::thread::spawn(move || rt::fai_drop(value)).join().unwrap();
    assert_eq!(storage::current(), storage::Storage::default());
    assert_eq!(rt::live_count(), 0);
    retained
}

#[test]
fn a_transferred_cell_retains_its_slab_until_the_receiver_releases_it() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    with_array_factory(|factory| {
        let retained = transfer(32, factory);
        assert_eq!(retained.slab_bytes, 64 * 1024);
        assert_eq!(retained.mapped_bytes, 0);
    });
}

#[test]
fn a_transferred_large_array_retains_only_its_mapping() {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    with_array_factory(|factory| {
        let retained = transfer(4096, factory);
        assert_eq!(retained.slab_bytes, 0);
        assert_eq!(retained.mapped_bytes, 4096 * 8 + 64);
    });
}

const RETAINED_HEADERS: &str = r#"
let keepHeaders rounds text slots =
  if rounds <= 0 then slots else
    let bytes = Bytes.concat (Bytes.fromString text) (Bytes.fromString "\r\nX: final\r\n\r\n")
    match parseRequestHeadMeta bytes with
    | Err _ -> Array.empty
    | Ok (_, _, headers, _, _) ->
      keepHeaders (rounds - 1) text (Array.unsafeSet (rounds % 4) headers slots)

public headerStorage : Int -> Int -> Int
let headerStorage rounds size =
  let text = "GET / HTTP/1.1\r\nCookie: " ++ String.joinArray "" (Array.repeat size "x")
  let retained = keepHeaders rounds text (Array.repeat 4 Headers.empty)
  Array.foldl (fun total headers -> total + String.length (Option.withDefault "" (Headers.get "Cookie" headers))) 0 retained

public main : Runtime -> Unit
let main _ = ()
"#;

#[track_caller]
fn bounded_header_storage(size: i64) {
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let outer = storage::current();
    assert_eq!(outer, storage::Storage::default());
    let observe = |rounds| {
        let result = std::thread::spawn(move || {
            let mut db = FaiDatabase::new();
            fai_types::std_lib::load_std(&mut db);
            let file = db
                .all_source_files()
                .into_iter()
                .find(|file| file.path(&db).ends_with("/Http.fai"))
                .unwrap();
            let text = format!("{}{RETAINED_HEADERS}", file.text(&db));
            file.set_text(&mut db).to(text);
            let mut program = fai_driver::jit_compile(&db, file).unwrap();
            let function = program.function(Symbol::intern("headerStorage")).unwrap();
            let before = (rt::live_count(), rt::live_bytes());
            rt::reset_allocations();
            let value = rt::apply(function, &[rt::make_int(rounds), rt::make_int(size)]);
            let actual = rt::read_int(value);
            rt::fai_drop(value);
            assert_eq!(actual, 4 * size);
            assert_eq!((rt::live_count(), rt::live_bytes()), before);
            let retained = storage::current();
            assert_eq!(retained.mapped_bytes, outer.mapped_bytes);
            assert_eq!(retained.system_bytes, outer.system_bytes);
            (rt::peak_live_bytes() - before.1, storage::peak_bytes(), retained)
        })
        .join()
        .unwrap();
        assert_eq!(storage::current(), outer);
        result
    };
    let short = observe(12);
    let long = observe(1200);
    assert!(short.0 > 0 && short.0 < 20 * size + 100_000, "{short:?}");
    assert_eq!(short, long, "a fixed retained-header window must use bounded storage");
}

#[test]
fn retained_system_sized_headers_use_bounded_storage() {
    bounded_header_storage(8192);
}

#[test]
fn retained_mapped_headers_release_all_mappings() {
    bounded_header_storage(32768);
}
