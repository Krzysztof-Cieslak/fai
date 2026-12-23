//! Compile the original integration test modules against one of two
//! retained-image providers. Only this explicitly selected test target
//! accepts native batches. The production driver has no replay switch.

extern crate fai_driver as reference;
extern crate self as fai_driver;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use fai_clif_adapter::TestImage;
use fai_db::{AllocationControl, Db, SourceFile};
use fai_diagnostics::Diagnostic;
use fai_syntax::Symbol;
// The same files contain independent contract, incremental, bundle and
// linker tests. They must build, but the image runner only selects cases
// that exercise jit_compile or jit_run_program and verifies both receipts.
use reference::{
    TestConfig, build_native, build_run_bundle, bundle_from_slice, jit_run_bundle, object_code,
    test,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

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

fn inputs(db: &dyn Db, entry: SourceFile) -> Value {
    assert!(!entry.is_std(db));
    let (mut std, mut files) = (BTreeMap::new(), BTreeMap::new());
    for file in db.all_source_files() {
        let path = file.path(db).as_str();
        let text = file.text(db).as_str();
        if file.is_std(db) {
            assert!(std.insert(path, digest(text.as_bytes())).is_none());
        } else {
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
    json!({
        "files": files,
        "focus": entry.path(db).as_str(),
        "mode": mode,
        "standard": std
    })
}

fn replay(input: &Value) -> Option<(TestImage, String)> {
    let directory = PathBuf::from(std::env::var_os("FAI_RETAINED_IMAGES")?);
    assert!(directory.is_absolute());
    let key = digest(serde_json::to_string(input).unwrap().as_bytes());
    let path = directory.join(format!("{key}.json"));
    let info = fs::symlink_metadata(&path).unwrap();
    assert!(info.is_file() && info.len() <= 64 << 20);
    let bytes = fs::read(path).unwrap();
    assert!(bytes.len() <= 64 << 20);
    let program = TestImage::prepare(&bytes).expect("link the Fai test image");
    Some((program, digest(&bytes)))
}

fn jit_run_program(db: &dyn Db, file: SourceFile) -> reference::RunOutcome {
    let input = inputs(db, file);
    let scope = fai_resolve::module_name(db, file).unwrap().0;
    let (result, image) = match replay(&input) {
        None => (reference::jit_run_program(db, file), None),
        Some((program, digest)) => {
            // The host only supplies an image after a clean compilation.
            let result =
                reference::RunOutcome { exit_code: program.run(), diagnostics: Vec::new() };
            (result, Some(digest))
        }
    };
    let id = std::thread::current();
    let record = json!({
        "test": id.name(), "input": input, "image": image, "scope": scope.as_str(),
        "exit": result.exit_code,
    });
    eprintln!("FAI_RETAINED_IMAGE:{record}");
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
                let hash = digest(format!("{}.{name_text}", self.scope).as_bytes());
                image.function(&format!("ff_{hash}_closure"))
            }
        };
        if result.is_some() {
            *self.lookups.entry(name_text.to_owned()).or_default() += 1;
        }
        result
    }
}

impl Drop for CompiledProgram {
    fn drop(&mut self) {
        let id = std::thread::current();
        let record = json!({
            "test": id.name(),
            "input": self.input,
            "image": self.image,
            "scope": self.scope,
            "lookups": self.lookups,
        });
        eprintln!("FAI_RETAINED_IMAGE:{record}");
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
#[path = "../tests/allocation_controls.rs"]
mod allocation_controls;
#[path = "../tests/array_repeat.rs"]
mod array_repeat;
#[path = "../tests/arrays.rs"]
mod arrays;
#[path = "../tests/borrowed_result_inputs.rs"]
mod borrowed_result_inputs;
#[path = "../tests/bytes.rs"]
mod bytes;
#[path = "../tests/bytes_search.rs"]
mod bytes_search;
#[path = "../tests/calendar_limits.rs"]
mod calendar_limits;
#[path = "../tests/canonical_comparator.rs"]
mod canonical_comparator;
#[path = "../tests/compact_data.rs"]
mod compact_data;
#[path = "../tests/concurrent_arrays.rs"]
mod concurrent_arrays;
#[path = "../tests/concurrent_literals.rs"]
mod concurrent_literals;
#[path = "../tests/constants.rs"]
mod constants;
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
#[path = "../tests/fixed_point_loops.rs"]
mod fixed_point_loops;
#[path = "../tests/float_literals.rs"]
mod float_literals;
#[path = "../tests/float_semantics.rs"]
mod float_semantics;
#[path = "../tests/fusion.rs"]
mod fusion;
#[path = "../tests/generic_options.rs"]
mod generic_options;
#[path = "../tests/hash_containers.rs"]
mod hash_containers;
#[path = "../tests/hash_rehash.rs"]
mod hash_rehash;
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
#[path = "../tests/match_fallthrough.rs"]
mod match_fallthrough;
#[path = "../tests/materialized_streams.rs"]
mod materialized_streams;
#[path = "../tests/merge_reuse.rs"]
mod merge_reuse;
#[path = "../tests/native_result_returns.rs"]
mod native_result_returns;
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
#[path = "../tests/period.rs"]
mod period;
#[path = "../tests/power_two_divisibility.rs"]
mod power_two_divisibility;
#[path = "../tests/repeated_scalar_maps.rs"]
mod repeated_scalar_maps;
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
#[path = "../tests/sroa.rs"]
mod sroa;
#[path = "../tests/static_partials.rs"]
mod static_partials;
#[path = "../tests/std_stack_safety.rs"]
mod std_stack_safety;
#[path = "../tests/string_append.rs"]
mod string_append;
#[path = "../tests/string_literal_eq.rs"]
mod string_literal_eq;
#[path = "../tests/string_loop_reentry.rs"]
mod string_loop_reentry;
#[path = "../tests/temporary_decimal.rs"]
mod temporary_decimal;
#[path = "../tests/text_parsing.rs"]
mod text_parsing;
#[path = "../tests/text_slicing.rs"]
mod text_slicing;
#[path = "../tests/time_arithmetic.rs"]
mod time_arithmetic;
#[path = "../tests/uniform_int_callbacks.rs"]
mod uniform_int_callbacks;
#[path = "../tests/union_returns.rs"]
mod union_returns;
#[path = "../tests/wbt.rs"]
mod wbt;
