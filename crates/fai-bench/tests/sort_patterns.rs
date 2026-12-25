//! Sorting benchmark fixtures must observe order and match every language peer.

use fai_bench::compiler::Source;
use fai_bench::sorting::{self, Case};

#[path = "support/sorting.rs"]
mod probe;

#[test]
fn distribution_source_is_canonical() {
    Source::new(sorting::SOURCE).check_format();
}

#[test]
fn compiled_no_sort_negative_control_disagrees_with_oracle() {
    let source = sorting::program(Case { pattern: 1, n: 6 }).replace("Array.sort", "identity");
    let output = Source::new(&source).run(&[]);
    let actual = String::from_utf8(output.stdout).unwrap().trim().parse::<i64>().unwrap();
    assert_eq!(actual, sorting::checksum(&sorting::input(1, 6)));
    assert_ne!(actual, sorting::run(1, 6));
}

#[track_caller]
fn check(pattern: usize, n: usize) {
    let input = sorting::input(pattern, n);
    let mut sorted = input.clone();
    sorted.sort();
    probe::compare(
        sorting::SOURCE,
        pattern,
        n,
        &format!("sortedValues {pattern} {n}"),
        &input,
        &sorted,
    );
    if let Some(binary) = fai_bench::ocaml::baseline() {
        let output = std::process::Command::new(binary)
            .args([sorting::PATTERNS[pattern], &n.to_string()])
            .output()
            .unwrap();
        fai_bench::benchmark_process::ExpectedAnswer::Int(sorting::checksum(&sorted))
            .verify("OCaml sort distribution", &output)
            .unwrap();
    }
}

#[test]
fn ascending_matches_peers() {
    check(0, 37);
}
#[test]
fn descending_matches_peers() {
    check(1, 37);
}
#[test]
fn shuffled_matches_peers() {
    check(2, 37);
}
#[test]
fn equal_matches_peers() {
    check(3, 37);
}
#[test]
fn few_keys_match_peers() {
    check(4, 37);
}
#[test]
fn partial_runs_match_peers() {
    check(5, 37);
}
#[test]
fn empty_input_matches_peers() {
    check(2, 0);
}
#[test]
fn singleton_matches_peers() {
    check(5, 1);
}

#[test]
fn a_no_sort_negative_control_has_the_wrong_answer() {
    let descending = sorting::input(1, 6);
    assert_ne!(sorting::checksum(&descending), sorting::run(1, 6));
}

#[test]
fn an_adjacent_inversion_changes_the_checksum() {
    let mut values = sorting::input(0, 6);
    values.swap(2, 3);
    assert_ne!(sorting::checksum(&values), sorting::run(0, 6));
}

#[test]
fn missing_or_duplicated_elements_change_the_checksum() {
    let values = vec![0, 1, 2, 3, 4, 4];
    assert_ne!(sorting::checksum(&values), sorting::run(0, 6));
}

#[test]
fn every_distribution_and_size_has_an_ocaml_dispatch_and_case() {
    let baseline = include_str!("../ocaml/baseline.ml");
    for (pattern, name) in sorting::PATTERNS.iter().enumerate() {
        assert!(baseline.contains(&format!("\"{name}\"")));
        assert!(sorting::CASES.iter().any(|c| c.pattern == pattern && c.n == 6000));
        assert!(sorting::CASES.iter().any(|c| c.pattern == pattern && c.n == 80000));
    }
    assert_eq!(sorting::CASES.len(), sorting::PATTERNS.len() * 2);
    assert!(sorting::program(Case { pattern: 2, n: 6000 }).contains("run 2 6000"));
}

mod proptests {
    use super::*;
    use proptest::prelude::*;
    proptest! {
        #[test]
        fn shuffled_and_runs_are_permutations(n in 0usize..1000) {
            let mut shuffled = sorting::input(2,n);
            let mut runs = sorting::input(5,n);
            shuffled.sort(); runs.sort();
            prop_assert_eq!(shuffled,sorting::input(0,n));
            prop_assert_eq!(runs,sorting::input(0,n));
        }
    }
}
