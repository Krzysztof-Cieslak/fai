//! Validation for the runtime-benchmark sample algorithms under
//! `samples/algorithms/`: each must be canonically formatted, typecheck cleanly,
//! pass its contracts, and run its `main` to the value the shared Rust reference
//! ([`fai_bench::algorithms`]) computes.
//!
//! Running `main` exercises the large workload the AOT bench builds, and
//! comparing its output to the Rust oracle at the registered `aot_size` confirms
//! both the algorithm's correctness and that the size baked into the sample
//! matches the bench registry. The compiler suite separately checks contracts
//! for every algorithm in its own sample workspace.

use fai_bench::algorithms::{ALGORITHMS, Oracle, by_module, expr_eval};
use fai_bench::benchmark_process::ExpectedAnswer;
use fai_bench::compiler::Source;

#[track_caller]
fn validate(module: &str) {
    let algo = by_module(module).expect("registered algorithm");
    let src = algo.source();
    let baked = format!("({} {})", algo.entry, algo.aot_size);
    assert!(src.contains(&baked), "{module}.fai main should call `{baked}`");
    let program = Source::new(src);
    program.check_format();
    ExpectedAnswer::for_algorithm(algo).verify(module, &program.run(&[])).unwrap();
}

#[test]
fn fib_sample_is_valid() {
    validate("Fib");
}

#[test]
fn collatz_sample_is_valid() {
    validate("Collatz");
}

#[test]
fn map_sum_sample_is_valid() {
    validate("MapSum");
}

#[test]
fn merge_sort_sample_is_valid() {
    validate("MergeSort");
}

#[test]
fn binary_trees_sample_is_valid() {
    validate("BinaryTrees");
}

#[test]
fn pi_sample_is_valid() {
    validate("Pi");
}

#[test]
fn dict_histogram_sample_is_valid() {
    validate("DictHistogram");
}

#[test]
fn word_count_sample_is_valid() {
    validate("WordCount");
}

#[test]
fn map_sum_shared_sample_is_valid() {
    validate("MapSumShared");
}

#[test]
fn set_dedup_sample_is_valid() {
    validate("SetDedup");
}

#[test]
fn fold_pipeline_sample_is_valid() {
    validate("FoldPipeline");
}

#[test]
fn interface_dispatch_sample_is_valid() {
    validate("InterfaceDispatch");
}

#[test]
fn particles_sample_is_valid() {
    validate("Particles");
}

#[test]
fn vec_mat_sample_is_valid() {
    validate("VecMat");
}

#[test]
fn nqueens_sample_is_valid() {
    validate("NQueens");
}

#[test]
fn matrix_multiply_sample_is_valid() {
    validate("MatrixMultiply");
}

#[test]
fn float_matrix_multiply_sample_is_valid() {
    validate("FloatMatrixMultiply");
}

#[test]
fn levenshtein_sample_is_valid() {
    validate("Levenshtein");
}

#[test]
fn game_of_life_sample_is_valid() {
    validate("GameOfLife");
}

#[test]
fn spectral_norm_sample_is_valid() {
    validate("SpectralNorm");
}

#[test]
fn mandelbrot_sample_is_valid() {
    validate("Mandelbrot");
}

#[test]
fn ackermann_sample_is_valid() {
    validate("Ackermann");
}

#[test]
fn prng_xorshift_sample_is_valid() {
    validate("PrngXorshift");
}

#[test]
fn expr_eval_sample_is_valid() {
    validate("ExprEval");
}

/// The `expr_eval` oracle parses a thousands-long token list into a deep `Expr`
/// tree; building, evaluating, or freeing either one with native recursion would
/// overflow a small stack (a Windows test process runs on a ~1 MiB main-thread
/// stack, where an earlier recursive version did overflow). Run it on a
/// deliberately tiny stack to guard against reintroducing that recursion — it must
/// keep its deep work on the heap.
#[test]
fn expr_eval_oracle_uses_no_deep_recursion() {
    let on_small_stack = std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| expr_eval(4_000))
        .expect("spawn worker")
        .join()
        .expect("expr_eval must not overflow a 128 KiB stack");
    assert_eq!(on_small_stack, expr_eval(4_000));
}

#[test]
fn graph_bfs_sample_is_valid() {
    validate("GraphBFS");
}

#[test]
fn coin_change_sample_is_valid() {
    validate("CoinChange");
}

#[test]
fn fib_memo_sample_is_valid() {
    validate("FibMemo");
}

#[test]
fn quicksort_sample_is_valid() {
    validate("QuickSort");
}

#[test]
fn sieve_sample_is_valid() {
    validate("Sieve");
}

#[test]
fn nbody_sample_is_valid() {
    validate("NBody");
}

#[test]
fn fannkuch_sample_is_valid() {
    validate("Fannkuch");
}

#[test]
fn union_find_sample_is_valid() {
    validate("UnionFind");
}

#[test]
fn json_serialize_sample_is_valid() {
    validate("JsonSerialize");
}

#[test]
fn string_build_sample_is_valid() {
    validate("StringBuild");
}

#[test]
fn string_slice_sample_is_valid() {
    validate("StringSlice");
}

#[test]
fn option_eval_sample_is_valid() {
    validate("OptionEval");
}

#[test]
fn int_eval_sample_is_valid() {
    validate("IntEval");
}

#[test]
fn option_path_sample_is_valid() {
    validate("OptionPath");
}

#[test]
fn option_tree_find_sample_is_valid() {
    validate("OptionTreeFind");
}

#[test]
fn list_sort_sample_is_valid() {
    validate("ListSort");
}

/// The hand-maintained algorithm lists must not drift from the registry: the two
/// runtime benches (`algorithms_jit`/`algorithms_aot`) name each module in a
/// `algorithm_benches!` row, the OCaml baseline dispatches each module by name,
/// and this file declares a `validate` test per module. `algorithms_mem` and
/// `algo-baseline` iterate the registry directly, so they need no guard. Reading
/// the sources keeps a future registry addition from silently skipping a bench,
/// the OCaml baseline, or its validation.
#[test]
fn registry_is_fully_covered() {
    let jit = include_str!("../benches/algorithms_jit.rs");
    let aot = include_str!("../benches/algorithms_aot.rs");
    let ocaml = include_str!("../ocaml/baseline.ml");
    let worker = include_str!("../src/bin/algo-worker.rs");
    let native = include_str!("aot_benchmarks.rs");
    let here = include_str!("algorithms.rs");
    for algo in ALGORITHMS {
        let benched = format!("\"{}\"", algo.module);
        assert!(
            jit.contains(&benched),
            "{} is registered but not benched in algorithms_jit.rs",
            algo.module
        );
        assert!(
            aot.contains(&benched),
            "{} is registered but not benched in algorithms_aot.rs",
            algo.module
        );
        assert!(
            ocaml.contains(&benched),
            "{} is registered but not dispatched in ocaml/baseline.ml",
            algo.module
        );
        assert!(worker.contains(&benched), "{} is missing from the native worker", algo.module);
        assert!(native.contains(&benched), "{} has no native worker validation", algo.module);
        let validated = format!("validate(\"{}\")", algo.module);
        assert!(
            here.contains(&validated),
            "{} is registered but has no validate(\"{}\") test",
            algo.module,
            algo.module
        );
    }
}

/// Each algorithm's OCaml baseline — the third delivered binary in the runtime and
/// memory comparison — must compute the same value as the shared Rust oracle at the
/// AOT workload size, so the comparison pits matching computations against each
/// other. Skipped when `ocamlopt` is not installed (the OCaml comparison is
/// optional locally; the Benchmarks workflow installs it and its bench re-checks
/// this). One looping test, rather than 40, so the OCaml baseline compiles once;
/// each assertion names its module, so a failure still says which one diverged.
#[test]
fn ocaml_baseline_matches_oracle() {
    let Some(exe) = fai_bench::ocaml::baseline() else {
        eprintln!("ocamlopt not found; skipping the OCaml baseline validation");
        return;
    };
    for algo in ALGORITHMS {
        let output = std::process::Command::new(exe)
            .args([algo.module, algo.aot_size.to_string().as_str()])
            .output()
            .expect("spawn ocaml baseline");
        assert!(
            output.status.success(),
            "{} ocaml baseline exited with {:?}",
            algo.module,
            output.status
        );
        let printed = std::str::from_utf8(&output.stdout).expect("ocaml output is UTF-8").trim();
        match algo.oracle {
            Oracle::Int(f) => {
                let got: i64 = printed.parse().unwrap_or_else(|_| {
                    panic!("{} ocaml printed an int: {printed:?}", algo.module)
                });
                assert_eq!(
                    got,
                    f(algo.aot_size),
                    "{} ocaml disagrees with the Rust oracle",
                    algo.module
                );
            }
            Oracle::Float(f) => {
                let got: f64 = printed.parse().unwrap_or_else(|_| {
                    panic!("{} ocaml printed a float: {printed:?}", algo.module)
                });
                let expected = f(algo.aot_size);
                let tolerance = 1e-6 * expected.abs().max(1.0);
                assert!(
                    (got - expected).abs() < tolerance,
                    "{} ocaml {got} differs from the Rust oracle {expected}",
                    algo.module
                );
            }
        }
    }
}
