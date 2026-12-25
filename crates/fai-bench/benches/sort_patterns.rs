//! Sorting distributions, with build/sort/checksum included and validation untimed.

fn main() {
    divan::main();
}

#[cfg(not(windows))]
mod aot {
    use divan::Bencher;
    use fai_bench::compiler::{Source, installed};
    use fai_bench::sorting::{CASES, Case, PATTERNS};
    use std::process::Command;

    fn measure(bencher: Bencher, case: &Case, make: impl Fn() -> Command + Sync) {
        let expected = fai_bench::benchmark_process::ExpectedAnswer::Int(fai_bench::sorting::run(
            case.pattern,
            case.n,
        ));
        let first = fai_bench::benchmark_process::spawn_checked(&mut make()).unwrap();
        expected.verify(&case.to_string(), &first).unwrap();
        bencher.bench(|| fai_bench::benchmark_process::spawn_checked(&mut make()).unwrap());
    }

    #[divan::bench(args = CASES)]
    fn rust(bencher: Bencher, case: &Case) {
        measure(bencher, case, || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_algo-baseline"));
            command.args([PATTERNS[case.pattern], &case.n.to_string()]);
            command
        });
    }

    #[divan::bench(args = CASES)]
    fn ocaml(bencher: Bencher, case: &Case) {
        let Some(binary) = fai_bench::ocaml::baseline() else { return };
        measure(bencher, case, || {
            let mut command = Command::new(binary);
            command.args([PATTERNS[case.pattern], &case.n.to_string()]);
            command
        });
    }

    #[divan::bench(args = CASES)]
    fn fai(bencher: Bencher, case: &Case) {
        installed().require_release();
        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join("sort");
        Source::new(&fai_bench::sorting::program(*case)).build(&binary);
        measure(bencher, case, || Command::new(&binary));
    }
}
