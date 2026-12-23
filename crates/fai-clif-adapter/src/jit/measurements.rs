//! Test-only observations of one exported, uniform Int function. The
//! compiler supplies the image; no expected values enter the worker.

use std::path::Path;
use std::sync::mpsc;

use fai_runtime::{self as rt, allocation_stats};
use serde_json::{Value, json};

use super::{Execution, Request, closure};
use crate::ir::{Fault, Result};

pub(super) fn validate(request: &Request, symbol: &str) -> Result<()> {
    for unit in &request.units {
        if let Some(cell) = unit.data.iter().find(|item| item.name == symbol && item.export) {
            return closure(unit, cell, 1);
        }
    }
    Err(Fault::new("missing exported measurement closure").at(symbol))
}

pub(super) fn observe(function: rt::Value, input: i64) -> Value {
    let baseline = (rt::live_count(), rt::live_bytes());
    rt::reset_allocations();
    let result = rt::apply(function, &[rt::make_int(input)]);
    let value = rt::read_int(result);
    rt::fai_drop(result);
    assert_eq!((rt::live_count(), rt::live_bytes()), baseline);
    let retained = allocation_stats::current();
    assert_eq!(retained.mapped_bytes, 0);
    assert_eq!(retained.system_bytes, 0);
    json!({
        "input": input, "result": value,
        "peakObjects": rt::peak_live_count() - baseline.0,
        "peakBytes": rt::peak_live_bytes() - baseline.1,
        "allocations": rt::allocations(), "arrayCopies": rt::array_copies(),
        "peakBacking": allocation_stats::peak_bytes(),
        "slabs": retained.slab_bytes, "mapped": retained.mapped_bytes, "system": retained.system_bytes,
    })
}

fn example() -> Value {
    let unit = |name: &str, arity: u64| {
        let words = [1_u64 << 38, 0, 48, 0, arity, 0];
        let bytes: Vec<_> = words.into_iter().flat_map(u64::to_le_bytes).collect();
        json!({
            "version": 1, "target": target_lexicon::HOST.to_string(),
            "settings": {"optLevel": "speed", "pic": false},
            "imports": [], "dataImports": ["FAI_CLOSURE_DESC"],
            "data": [{"name": name, "export": true, "writable": false, "align": 8, "bytes": bytes,
                     "relocations": [[8, "FAI_CLOSURE_DESC"], [24, "code"]]}],
            "functions": [{"signature": {"name": "code", "params": ["i64", "i64"], "returns": ["i64"]},
                "slots": [], "export": false, "blocks": [{"params": ["i64", "i64"],
                "ops": [{"const": ["i64", 85]}], "exit": {"return": [2]}}]}]
        })
    };
    json!({"version": 1, "units": [unit("entry", 1), unit("runtime", 0), unit("answer", 1)],
           "entry": "entry", "builder": "runtime", "concurrent": false, "arguments": []})
}

fn measure(image: Vec<u8>, symbol: String, input: i64) -> Value {
    let storage = allocation_stats::current();
    let (output, receive) = mpsc::channel();
    // The worker's pool is thread-local. Join before checking the release
    // of every retained slab, as in the runtime's allocator tests.
    let task = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || {
            let mode = Execution::Measure { symbol, input, output };
            super::run(&image, mode, None).unwrap()
        })
        .unwrap();
    assert_eq!(task.join().unwrap(), 0);
    assert_eq!(allocation_stats::current(), storage);
    receive.recv().unwrap()
}

#[test]
fn uniform_integer_call_releases_live_and_retained_storage() {
    let result = measure(serde_json::to_vec(&example()).unwrap(), "answer".into(), 123);
    assert_eq!(result["result"], 42);
    assert_eq!(result["allocations"], 0);
    if let Some(path) = std::env::var_os("FAI_TEST_MEASURE_IMAGE") {
        let bytes = crate::read(Path::new(&path)).unwrap();
        let symbol = std::env::var("FAI_TEST_MEASURE_CLOSURE").unwrap();
        let input = std::env::var("FAI_TEST_MEASURE_INPUT").unwrap().parse().unwrap();
        println!("FAI_TEST_MEASURE_RESULT:{}", measure(bytes, symbol, input));
    }
}

#[test]
fn wrong_arity_is_rejected_before_application() {
    let request = serde_json::from_value(example()).unwrap();
    assert!(validate(&request, "runtime").is_err());
}

#[test]
fn unexported_closure_is_not_a_measurement_entry() {
    let mut value = example();
    value["units"][2]["data"][0]["export"] = json!(false);
    let request = serde_json::from_value(value).unwrap();
    assert!(validate(&request, "answer").is_err());
}

#[cfg(feature = "test-images")]
fn retained() -> Value {
    let mut request = example();
    request["units"][2]["data"][0]["name"] = json!("retained_closure");
    request
}

#[test]
#[cfg(feature = "test-images")]
fn the_test_can_apply_a_retained_closure_more_than_once() {
    let raw = serde_json::to_vec(&retained()).unwrap();
    let program = super::TestImage::prepare(&raw).unwrap();
    let closure = program.function("retained_closure").unwrap();
    assert_eq!(rt::read_int(rt::apply(closure, &[rt::make_int(5)])), 42);
    assert_eq!(rt::read_int(rt::apply(closure, &[rt::make_int(7)])), 42);
    assert!(program.function("runtime").is_none());
    assert!(program.function("missing_closure").is_none());
}

#[test]
#[cfg(feature = "test-images")]
fn retained_closures_require_the_uniform_entry_layout() {
    let mut request = retained();
    request["units"][2]["data"][0]["bytes"][16] = json!(32);
    assert!(super::TestImage::prepare(&serde_json::to_vec(&request).unwrap()).is_err());
}

#[test]
#[cfg(feature = "test-images")]
fn retained_closures_must_be_immutable() {
    let mut request = retained();
    request["units"][2]["data"][0]["writable"] = json!(true);
    assert!(super::TestImage::prepare(&serde_json::to_vec(&request).unwrap()).is_err());
}

#[test]
#[cfg(feature = "test-images")]
fn retained_images_do_not_load_native_libraries() {
    let mut request = retained();
    request["libraries"] = json!([std::env::current_exe().unwrap()]);
    let error = super::TestImage::prepare(&serde_json::to_vec(&request).unwrap()).err().unwrap();
    assert!(error.contains("ordinary runtime imports only"), "{error}");
}

#[test]
#[cfg(feature = "test-images")]
fn retained_images_do_not_supply_program_arguments() {
    let mut request = retained();
    request["arguments"] = json!(["extra"]);
    assert!(super::TestImage::prepare(&serde_json::to_vec(&request).unwrap()).is_err());
}
