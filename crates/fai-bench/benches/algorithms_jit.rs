//! End-to-end JIT command latency. This includes starting the client, loading
//! the standalone source and running its isolated worker. Language comparisons
//! use the separate AOT workers.

use divan::Bencher;
use fai_bench::algorithms::by_module;
use fai_bench::benchmark_aot::{Entry, fai_program};
use fai_bench::benchmark_process::ExpectedAnswer;
use fai_bench::compiler::Source;

fn main() {
    divan::main();
}

fn bench_fai(bencher: Bencher, module: &str) {
    let algo = by_module(module).expect("registered algorithm");
    let program = Source::new(&fai_program(algo, Entry::Once));
    let size = algo.jit_size.to_string();
    let run = || program.run(&[&size]);
    ExpectedAnswer::at_size(algo, algo.jit_size).verify(module, &run()).unwrap();
    bencher.bench(run);
}

/// Declares one Fai execution measurement per registered workload.
macro_rules! algorithm_benches {
    ($($name:ident => $module:literal),* $(,)?) => {
        $(
            mod $name {
                use divan::Bencher;

                #[divan::bench]
                fn fai(bencher: Bencher) {
                    super::bench_fai(bencher, $module);
                }
            }
        )*
    };
}

algorithm_benches! {
    fib => "Fib",
    collatz => "Collatz",
    map_sum => "MapSum",
    merge_sort => "MergeSort",
    binary_trees => "BinaryTrees",
    pi => "Pi",
    dict_histogram => "DictHistogram",
    word_count => "WordCount",
    map_sum_shared => "MapSumShared",
    set_dedup => "SetDedup",
    fold_pipeline => "FoldPipeline",
    interface_dispatch => "InterfaceDispatch",
    particles => "Particles",
    vec_mat => "VecMat",
    nqueens => "NQueens",
    matrix_multiply => "MatrixMultiply",
    float_matrix_multiply => "FloatMatrixMultiply",
    levenshtein => "Levenshtein",
    game_of_life => "GameOfLife",
    spectral_norm => "SpectralNorm",
    mandelbrot => "Mandelbrot",
    ackermann => "Ackermann",
    prng_xorshift => "PrngXorshift",
    expr_eval => "ExprEval",
    graph_bfs => "GraphBFS",
    coin_change => "CoinChange",
    fib_memo => "FibMemo",
    quicksort => "QuickSort",
    sieve => "Sieve",
    nbody => "NBody",
    fannkuch => "Fannkuch",
    union_find => "UnionFind",
    json_serialize => "JsonSerialize",
    string_build => "StringBuild",
    string_slice => "StringSlice",
    option_eval => "OptionEval",
    int_eval => "IntEval",
    option_path => "OptionPath",
    option_tree_find => "OptionTreeFind",
    list_sort => "ListSort",
}
