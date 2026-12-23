//! Compile the original integration test modules against one of two
//! retained-image providers. Only this explicitly selected test target
//! accepts native batches. The production driver has no replay switch.

#![allow(
    clippy::duplicate_mod,
    reason = "each imported integration target also compiles alone with its own private support modules"
)]

extern crate fai_driver as reference;
extern crate self as fai_driver;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use fai_clif_adapter::TestImage;
use fai_db::{AllocationControl, Db, SourceFile, SourceOrigin, SourceRole, package_environment};
use fai_diagnostics::Diagnostic;
use fai_syntax::Symbol;
use reference::{
    CommandResult, NO_ENTRY_POINT, TestConfig, TestOutcome, build_example_plan, build_test_plan,
    check, check_examples_in_process, reachable_defs,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

mod contract_images;
mod transport;
use contract_images::{test, test as run_tests};
use transport::{build_native, build_run_bundle, bundle_from_slice, jit_run_bundle};

// The symbol-reader assertions consume the full object, including all
// wrappers. Keep ordinary Salsa object identity on every non-recording run.
fn object_code(
    db: &dyn Db,
    file: SourceFile,
    name: Symbol,
    concurrent: bool,
) -> std::sync::Arc<Vec<u8>> {
    if file.is_std(db) && test_name().starts_with("byte_spans::") {
        assert!(concurrent && file.path(db).ends_with("/Bytes.fai"));
        let entry = db.all_source_files().into_iter().find(|f| f.path(db) == "Main.fai").unwrap();
        let mut input = inputs(db, entry);
        input["transport"] = json!("object");
        let subject = format!("Bytes.{}", name.as_str());
        let (bytes, image) = match replay_file(&input, &format!("{subject}.o")) {
            None => (reference::object_code(db, file, name, concurrent), None),
            Some(path) => {
                let bytes = fs::read(path).unwrap();
                assert!(bytes.starts_with(b"\x7fELF"));
                let sha = digest(&bytes);
                (std::sync::Arc::new(bytes), Some(sha))
            }
        };
        let record = json!({
            "test": test_name(), "input": input, "scope": "Main", "image": image,
            "object": subject, "concurrent": concurrent,
        });
        receipt(record);
        return bytes;
    }
    let original = reference::object_code(db, file, name, concurrent);
    if !fai_test_cases::enabled() {
        return original;
    }
    assert!(!file.is_std(db));
    let (mode, bytes) = fai_test_cases::checked_value(
        db,
        file,
        "emittedObject",
        name.as_str(),
        (concurrent, (*original).clone()),
    );
    assert_eq!(mode, concurrent);
    std::sync::Arc::new(bytes)
}

thread_local! {
    static SHADOW: Cell<bool> = const { Cell::new(false) };
}

fn set_bce_shadow(on: bool) {
    SHADOW.set(on);
    reference::set_bce_shadow(on);
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

// A few original tests append declarations to the embedded implementation.
// Preserve the exact suffix independently from the unmodified SDK identity.
fn standard_prefix(path: &str) -> Option<&'static str> {
    match path {
        "<std>/collections/Array.fai" => Some(include_str!("../../../std/collections/Array.fai")),
        "<std>/collections/HashDict.fai" => {
            Some(include_str!("../../../std/collections/HashDict.fai"))
        }
        "<std>/collections/Dict.fai" => Some(include_str!("../../../std/collections/Dict.fai")),
        "<std>/collections/Set.fai" => Some(include_str!("../../../std/collections/Set.fai")),
        "<std>/networking/Http.fai" => Some(include_str!("../../../std/networking/Http.fai")),
        "<std>/primitives/TextPairs.fai" => {
            Some(include_str!("../../../std/primitives/TextPairs.fai"))
        }
        "<std>/primitives/Bytes.fai" => Some(include_str!("../../../std/primitives/Bytes.fai")),
        "<std>/primitives/String.fai" => Some(include_str!("../../../std/primitives/String.fai")),
        "<std>/Pairs.fai" => Some(""),
        _ => None,
    }
}

fn inputs(db: &dyn Db, entry: SourceFile) -> Value {
    sources(db, entry, false)
}

fn sources(db: &dyn Db, entry: SourceFile, contracts: bool) -> Value {
    let mut extension = None;
    let mut owners = BTreeMap::new();
    let (mut std, mut files) = (BTreeMap::new(), BTreeMap::new());
    for file in db.all_source_files() {
        let path = file.path(db).as_str();
        let text = file.text(db).as_str();
        if file.is_std(db) {
            let original = standard_prefix(path).unwrap_or(text);
            if original != text {
                let suffix = text.strip_prefix(original).expect("append-only test module");
                assert!(extension.replace(json!([path, suffix])).is_none());
            }
            if !original.is_empty() {
                assert!(std.insert(path, digest(original.as_bytes())).is_none());
            }
        } else {
            if let SourceOrigin::Package(id) = file.origin(db) {
                assert_eq!(file.role(db), &SourceRole::Library);
                let owner = package_environment(db, id).unwrap();
                let dependencies: BTreeMap<_, _> = owner
                    .dependencies(db)
                    .iter()
                    .map(|(alias, id)| (alias, package_environment(db, *id).unwrap().key(db)))
                    .collect();
                assert!(owners.insert(path, (owner.key(db), dependencies)).is_none());
            }
            assert!(files.insert(path, text).is_none());
        }
    }
    let mode = match (fai_db::allocation_control(db), SHADOW.get()) {
        (AllocationControl::Enabled, false) => "default",
        (AllocationControl::Enabled, true) => "shadow-bounds",
        (AllocationControl::NoScalarReplacement, false) => "no-scalar-replacement",
        (AllocationControl::NoFusion, false) => "no-fusion",
        (AllocationControl::NoReuse, false) => "no-reuse",
        _ => panic!("unsupported combination of test controls"),
    };
    let mode = if let Some(control) = std::env::var_os("FAI_RETAINED_CONTROL") {
        assert!(std::env::var_os("FAI_RETAINED_IMAGES").is_some());
        assert_eq!(mode, "default");
        assert_eq!(control, "no-static");
        "no-static"
    } else {
        mode
    };
    let mut input = json!({
        "files": files,
        "focus": entry.path(db).as_str(),
        "mode": mode,
        "standard": std
    });
    if let Some(extra) = extension {
        assert!(!contracts && mode == "default");
        assert!(!entry.is_std(db) || extra[0] == input["focus"]);
        input["extension"] = extra;
    } else {
        assert!(contracts || !entry.is_std(db));
    }
    if !owners.is_empty() {
        assert_eq!(owners.len(), files.len());
        assert!(input.get("extension").is_none() && !contracts && mode == "default");
        input["owners"] = json!(owners);
    }
    input
}

fn receipt(mut record: Value) {
    if let Some(thread) = std::thread::current().name()
        && record["test"] != thread
    {
        assert_eq!(record["test"], test_name());
        record["worker"] = json!(thread);
    }
    eprintln!("FAI_RETAINED_IMAGE:{record}");
}

fn test_name() -> String {
    let thread = std::thread::current();
    if let Some(name) = thread.name() {
        if let Some((
            module,
            "closure_worker"
            | "float_worker"
            | "repeat_overflow_worker"
            | "trap_worker"
            | "range_worker"
            | "fusion_worker"
            | "invalid_generated_worker_child"
            | "byte_fault_worker",
        )) = name.split_once("::")
            && let Ok(parent) = std::env::var("FAI_RETAINED_TEST")
        {
            assert!(parent.starts_with(&format!("{module}::")));
            return parent;
        }
        return name.to_owned();
    }
    // Each storage measurement starts with a fresh allocator on an unnamed
    // thread. The process runs exactly one explicitly selected test.
    let test = std::env::var("FAI_RETAINED_TEST").expect("isolated storage experiment");
    assert!(test.starts_with("perceus_storage::retained_"));
    test
}

fn replay_file(input: &Value, suffix: &str) -> Option<PathBuf> {
    let directory = PathBuf::from(std::env::var_os("FAI_RETAINED_IMAGES")?);
    assert!(directory.is_absolute());
    let key = digest(serde_json::to_string(input).unwrap().as_bytes());
    let path = directory.join(format!("{key}.{suffix}"));
    let info = fs::symlink_metadata(&path).unwrap();
    assert!(info.is_file() && info.len() <= 64 << 20);
    Some(path)
}

fn replay(input: &Value) -> Option<(TestImage, String)> {
    let path = replay_file(input, "json")?;
    let bytes = fs::read(path).unwrap();
    assert!(bytes.len() <= 64 << 20);
    let program = TestImage::prepare(&bytes).expect("link the Fai test image");
    Some((program, digest(&bytes)))
}

fn jit_run_program(db: &dyn Db, file: SourceFile) -> reference::RunOutcome {
    let input = inputs(db, file);
    let scope = fai_resolve::module_name(db, file).unwrap().0;
    let compiled = replay(&input);
    // For an expected runtime abort, the parent test checks the child's
    // status and diagnostic. No normal-return receipt can be issued here.
    if matches!(
        std::thread::current().name(),
        Some(
            "interface_choices::trap_worker"
                | "bytes_faults::byte_fault_worker"
                | "fusion_safety::fusion_worker"
        )
    ) {
        let record = json!({
            "test": test_name(), "input": input, "scope": scope.as_str(), "fault": true,
            "image": compiled.as_ref().map(|(_, digest)| digest),
        });
        receipt(record);
    }
    let (result, image) = match compiled {
        None => (reference::jit_run_program(db, file), None),
        Some((program, digest)) => {
            // The host only supplies an image after a clean compilation.
            let result =
                reference::RunOutcome { exit_code: program.run(), diagnostics: Vec::new() };
            (result, Some(digest))
        }
    };
    let record = json!({
        "test": test_name(), "input": input, "image": image, "scope": scope.as_str(),
        "exit": result.exit_code,
    });
    receipt(record);
    result
}

enum Provider {
    Rust(reference::CompiledProgram),
    Fai(TestImage),
}

struct CompiledProgram {
    provider: Provider,
    scope: String,
    image: Option<String>,
    input: Value,
    lookups: BTreeMap<String, usize>,
}

impl CompiledProgram {
    fn function(&mut self, name: Symbol) -> Option<i64> {
        let name_text = name.as_str();
        let result = match &mut self.provider {
            Provider::Rust(reference) => reference.function(name),
            Provider::Fai(image) => {
                let scope = if self.input["focus"] == "<std>/Pairs.fai"
                    && self.input.get("extension").is_some()
                {
                    "TextCells"
                } else {
                    &self.scope
                };
                let name = if let Some(owners) = self.input.get("owners") {
                    let owner = owners[self.input["focus"].as_str().unwrap()][0].as_str().unwrap();
                    format!("P{}$L${scope}.{name_text}", digest(owner.as_bytes()))
                } else {
                    format!("{scope}.{name_text}")
                };
                let hash = digest(name.as_bytes());
                image.function(&format!("ff_{hash}_closure"))
            }
        };
        if result.is_some() {
            *self.lookups.entry(name_text.to_owned()).or_default() += 1;
            if std::thread::current().name() == Some("array_repeat::repeat_overflow_worker") {
                let record = json!({
                    "test": test_name(), "input": self.input, "image": self.image, "scope": self.scope,
                    "fault": true, "lookups": self.lookups,
                });
                receipt(record);
            }
        }
        result
    }
}

impl Drop for CompiledProgram {
    fn drop(&mut self) {
        let record = json!({
            "test": test_name(),
            "input": self.input,
            "image": self.image,
            "scope": self.scope,
            "lookups": self.lookups,
        });
        receipt(record);
    }
}

fn jit_compile(db: &dyn Db, file: SourceFile) -> Result<CompiledProgram, Vec<Diagnostic>> {
    let input = inputs(db, file);
    let scope = fai_resolve::module_name(db, file).unwrap().0.as_str().to_owned();
    let (provider, image) = match replay(&input) {
        None => (Provider::Rust(reference::jit_compile(db, file)?), None),
        Some((program, hash)) => (Provider::Fai(program), Some(hash)),
    };
    Ok(CompiledProgram { provider, scope, input, image, lookups: BTreeMap::new() })
}

// Import the original functions, fixtures and assertions together. A
// separate test process is used for every case on both sides.
#[path = "../tests/affine_predicates.rs"]
mod affine_predicates;
#[path = "../tests/algorithms.rs"]
mod algorithms;
#[path = "../tests/allocation_controls.rs"]
mod allocation_controls;
#[path = "../tests/aot_benchmarks.rs"]
mod aot_benchmarks;
#[path = "../tests/array_repeat.rs"]
mod array_repeat;
#[path = "../tests/array_sort.rs"]
mod array_sort;
#[path = "../tests/arrays.rs"]
mod arrays;
#[path = "../tests/boolean_control.rs"]
mod boolean_control;
#[path = "../tests/borrowed_buffer_scans.rs"]
mod borrowed_buffer_scans;
#[path = "../tests/borrowed_result_inputs.rs"]
mod borrowed_result_inputs;
#[path = "../../fai-driver/src/build_tests.rs"]
mod build_tests;
#[path = "../tests/bulk_tree_balance.rs"]
mod bulk_tree_balance;
#[path = "../tests/bundle.rs"]
mod bundle;
#[path = "../tests/byte_spans.rs"]
mod byte_spans;
#[path = "../tests/bytes.rs"]
mod bytes;
#[path = "../tests/bytes_faults.rs"]
mod bytes_faults;
#[path = "../tests/bytes_search.rs"]
mod bytes_search;
#[path = "../tests/calendar_limits.rs"]
mod calendar_limits;
#[path = "../tests/canonical_comparator.rs"]
mod canonical_comparator;
#[path = "../tests/closure_escape.rs"]
mod closure_escape;
#[path = "../tests/compact_construction.rs"]
mod compact_construction;
#[path = "../tests/compact_data.rs"]
mod compact_data;
#[path = "../tests/compression.rs"]
mod compression;
#[path = "../tests/concat_folds.rs"]
mod concat_folds;
#[path = "../tests/concurrency.rs"]
mod concurrency;
#[path = "../tests/concurrent_arrays.rs"]
mod concurrent_arrays;
#[path = "../tests/concurrent_literals.rs"]
mod concurrent_literals;
#[path = "../tests/constants.rs"]
mod constants;
#[path = "../tests/consume_fields.rs"]
mod consume_fields;
#[path = "../tests/contracts.rs"]
mod contracts;
#[path = "../tests/crypto.rs"]
mod crypto;
#[path = "../tests/data_projections.rs"]
mod data_projections;
#[path = "../tests/data_searches.rs"]
mod data_searches;
#[path = "../tests/datetime_format.rs"]
mod datetime_format;
#[path = "../tests/demanded_results.rs"]
mod demanded_results;
#[path = "../tests/direct_result_returns.rs"]
mod direct_result_returns;
#[path = "../tests/dying_fields.rs"]
mod dying_fields;
#[path = "../tests/filesystem.rs"]
mod filesystem;
#[path = "../tests/fixed_point_loops.rs"]
mod fixed_point_loops;
#[path = "../tests/float_layout.rs"]
mod float_layout;
#[path = "../tests/float_literals.rs"]
mod float_literals;
#[path = "../tests/float_semantics.rs"]
mod float_semantics;
#[path = "../tests/fused_ranges.rs"]
mod fused_ranges;
#[path = "../tests/fusion.rs"]
mod fusion;
#[path = "../tests/fusion_safety.rs"]
mod fusion_safety;
#[path = "../tests/generated_loop_facts.rs"]
mod generated_loop_facts;
#[path = "../tests/generic_options.rs"]
mod generic_options;
#[path = "../tests/handle_identity.rs"]
mod handle_identity;
#[path = "../tests/hash_containers.rs"]
mod hash_containers;
#[path = "../tests/hash_rehash.rs"]
mod hash_rehash;
#[path = "../tests/hash_update.rs"]
mod hash_update;
#[path = "../tests/http.rs"]
mod http;
#[path = "../tests/http_framing.rs"]
mod http_framing;
#[path = "../tests/http_headers.rs"]
mod http_headers;
#[path = "../tests/http_keep_alive.rs"]
mod http_keep_alive;
#[path = "../tests/http_producer.rs"]
mod http_producer;
#[path = "../tests/http_redirect_bodies.rs"]
mod http_redirect_bodies;
#[path = "../tests/http_retry.rs"]
mod http_retry;
#[path = "../tests/http_scoped.rs"]
mod http_scoped;
#[path = "../tests/http_serialization.rs"]
mod http_serialization;
#[path = "../tests/immutable_buffers.rs"]
mod immutable_buffers;
#[path = "../tests/initializer_order.rs"]
mod initializer_order;
#[path = "../tests/integer_state_returns.rs"]
mod integer_state_returns;
#[path = "../tests/interface_choices.rs"]
mod interface_choices;
#[path = "../tests/interface_instances.rs"]
mod interface_instances;
#[path = "../tests/levenshtein.rs"]
mod levenshtein;
#[path = "../tests/list_concat.rs"]
mod list_concat;
#[path = "../tests/list_sort.rs"]
mod list_sort;
#[path = "../tests/local_constructors.rs"]
mod local_constructors;
#[path = "../tests/locality.rs"]
mod locality;
#[path = "../tests/match_fallthrough.rs"]
mod match_fallthrough;
#[path = "../tests/matched_workloads.rs"]
mod matched_workloads;
#[path = "../tests/materialized_streams.rs"]
mod materialized_streams;
#[path = "../tests/memory_measurements.rs"]
mod memory_measurements;
#[path = "../tests/merge_reuse.rs"]
mod merge_reuse;
#[path = "../tests/mutual_reuse.rs"]
mod mutual_reuse;
#[path = "../tests/named_suites.rs"]
mod named_suites;
#[path = "../tests/native_result_returns.rs"]
mod native_result_returns;
#[path = "../tests/net.rs"]
mod net;
#[path = "../tests/network_ports.rs"]
mod network_ports;
#[path = "../tests/niche.rs"]
mod niche;
#[path = "../tests/nonnegative_division.rs"]
mod nonnegative_division;
#[path = "../tests/numeric_array_loops.rs"]
mod numeric_array_loops;
#[path = "../tests/ordered_arrays.rs"]
mod ordered_arrays;
#[path = "../tests/ordered_literal_folds.rs"]
mod ordered_literal_folds;
#[path = "../tests/owned_maps.rs"]
mod owned_maps;
#[path = "../tests/owned_returns.rs"]
mod owned_returns;
#[path = "../tests/package_imports.rs"]
mod package_imports;
#[path = "../tests/paths.rs"]
mod paths;
#[path = "../tests/perceus_storage.rs"]
mod perceus_storage;
#[path = "../tests/period.rs"]
mod period;
#[path = "../tests/permuted_operands.rs"]
mod permuted_operands;
#[path = "../tests/power_two_divisibility.rs"]
mod power_two_divisibility;
#[path = "../tests/primitive_forwarding.rs"]
mod primitive_forwarding;
#[path = "../tests/process.rs"]
mod process;
#[path = "../tests/regex.rs"]
mod regex;
#[path = "../tests/repeated_scalar_maps.rs"]
mod repeated_scalar_maps;
#[path = "../tests/result_callbacks.rs"]
mod result_callbacks;
#[path = "../tests/scalar_list_scans.rs"]
mod scalar_list_scans;
#[path = "../tests/scalar_peeling_depth.rs"]
mod scalar_peeling_depth;
#[path = "../tests/scalar_selects.rs"]
mod scalar_selects;
#[path = "../tests/scalar_specialization.rs"]
mod scalar_specialization;
#[path = "../tests/scalar_tail_selects.rs"]
mod scalar_tail_selects;
#[path = "../tests/scaled_integer_multiples.rs"]
mod scaled_integer_multiples;
#[path = "../tests/shared_int_boxes.rs"]
mod shared_int_boxes;
#[path = "../tests/sort_patterns.rs"]
mod sort_patterns;
#[path = "../tests/sqlite.rs"]
mod sqlite;
#[path = "../tests/sroa.rs"]
mod sroa;
#[path = "../tests/static_partials.rs"]
mod static_partials;
#[path = "../tests/static_text_pairs.rs"]
mod static_text_pairs;
#[path = "../tests/std_stack_safety.rs"]
mod std_stack_safety;
#[path = "../tests/string_append.rs"]
mod string_append;
#[path = "../tests/string_indices.rs"]
mod string_indices;
#[path = "../tests/string_literal_eq.rs"]
mod string_literal_eq;
#[path = "../tests/string_loop_reentry.rs"]
mod string_loop_reentry;
#[path = "../tests/temporary_decimal.rs"]
mod temporary_decimal;
#[path = "../tests/terminal.rs"]
mod terminal;
#[path = "../tests/text_pair_encoding.rs"]
mod text_pair_encoding;
#[path = "../tests/text_parsing.rs"]
mod text_parsing;
#[path = "../tests/text_slicing.rs"]
mod text_slicing;
#[path = "../tests/time_arithmetic.rs"]
mod time_arithmetic;
#[path = "../tests/tree_lookup.rs"]
mod tree_lookup;
#[path = "../tests/uniform_int_callbacks.rs"]
mod uniform_int_callbacks;
#[path = "../tests/union_returns.rs"]
mod union_returns;
#[path = "../tests/url.rs"]
mod url;
#[path = "../tests/wbt.rs"]
mod wbt;
