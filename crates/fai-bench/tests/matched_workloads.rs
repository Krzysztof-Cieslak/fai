//! Structural and negative controls for the source-matched benchmark algorithms.

use fai_bench::algorithms::by_module;
use fai_bench::benchmark_aot::{self, Entry};
use fai_bench::compiler::Source;
use fai_bench::sorting;
use std::process::Command;

#[path = "support/sorting.rs"]
mod probe;

#[track_caller]
fn check_merge(pattern: usize, n: usize) {
    let algorithm = by_module("MergeSort").unwrap();
    let input = sorting::input(pattern, n);
    let mut expected = input.clone();
    expected.sort();
    assert_eq!(sorting::merge_sort(input.clone()), expected);
    probe::compare(algorithm.source(), pattern, n, "sortValues values", &input, &expected);

    let literal = |values: &[i64]| values.iter().map(i64::to_string).collect::<Vec<_>>().join("; ");
    let source = format!(
        "{}\nlet () =\n  let input = sort_input {pattern} {n} in\n  assert (Array.to_list input = [{}]);\n  assert (Array.to_list (merge_sort_values input) = [{}])\n",
        fai_bench::ocaml::isolated_source(algorithm, Entry::Once),
        literal(&input),
        literal(&expected)
    );
    if let Some(binary) = fai_bench::ocaml::build("matched-merge", &source) {
        let output = Command::new(binary).arg(n.to_string()).output().unwrap();
        fai_bench::benchmark_process::ExpectedAnswer::at_size(algorithm, n as i64)
            .verify("matched OCaml merge", &output)
            .unwrap();
    }
}

macro_rules! merge_cases {
    ($($name:ident => ($pattern:literal, $n:literal)),* $(,)?) => {
        $(#[test] fn $name() { check_merge($pattern, $n); })*
    };
}

merge_cases! {
    merge_empty => (2, 0),
    merge_singleton => (2, 1),
    merge_ascending => (0, 65),
    merge_descending => (1, 65),
    merge_shuffled => (2, 65),
    merge_equal => (3, 65),
    merge_few_keys => (4, 65),
    merge_partial_run => (5, 65),
}

#[test]
fn removing_the_merge_sort_changes_the_checked_answer() {
    let algorithm = by_module("MergeSort").unwrap();
    let source =
        algorithm.source().replace("sortValues (generate pattern n)", "generate pattern n");
    assert_ne!(source, algorithm.source());
    let program = benchmark_aot::fai_program_from(&source, "run", false, Entry::Once);
    let output = Source::new(&program).run(&["65"]);
    let actual = String::from_utf8(output.stdout).unwrap().trim().parse::<i64>().unwrap();
    assert_eq!(actual, sorting::checksum(&sorting::input(2, 65)));
    assert_ne!(actual, sorting::checksum(&sorting::input(0, 65)));
}
