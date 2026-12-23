//! Preserve standalone names and the shared numbering across an entire local environment.

use std::collections::BTreeMap;

#[path = "types.rs"]
mod types;

#[track_caller]
fn environment(source: &str, function: &str) {
    if fai_test_cases::enabled() {
        let outcome = fai_tests::check_source(source);
        if !outcome.has_errors() {
            let solved = types::definitions(&outcome);
            fai_test_cases::program("environment", source, function, &solved[function]);
        }
    }
}

#[track_caller]
pub(super) fn local_type(source: &str, function: &str, name: &str) -> String {
    let ty = fai_tests::local_type(source, function, name);
    let (_, ty) = fai_test_cases::value("local", source, function, (name.to_owned(), ty));
    environment(source, function);
    ty
}

#[track_caller]
pub(super) fn local_types(source: &str, function: &str) -> BTreeMap<String, String> {
    let types = fai_tests::local_types(source, function);
    let types = fai_test_cases::value("locals", source, function, types);
    environment(source, function);
    types
}
