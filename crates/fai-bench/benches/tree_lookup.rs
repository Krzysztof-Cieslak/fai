//! Matched binary nodes and explicit BTreeMap/Map alternatives, by measured phase.

use fai_bench::tree_lookup::KEYS;

#[path = "support/tree_fixture.rs"]
mod fixture;

fn main() {
    fixture::validate(KEYS);
    divan::main();
}

#[cfg(not(windows))]
mod native {
    use divan::Bencher;
    use fai_bench::compiler::{Source, installed};
    use fai_bench::tree_lookup::{self as tree, QUERIES};
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::mpsc::{self, Receiver};
    use std::thread::JoinHandle;
    use std::time::Duration;
    use wait_timeout::ChildExt;

    struct Worker {
        child: Child,
        input: Option<ChildStdin>,
        lines: Receiver<String>,
        reader: Option<JoinHandle<()>>,
    }

    impl Worker {
        fn start(mut command: Command) -> Self {
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap();
            let input = child.stdin.take();
            let output = child.stdout.take().unwrap();
            let (send, lines) = mpsc::channel();
            let reader = std::thread::spawn(move || {
                for line in BufReader::new(output).lines() {
                    let Ok(line) = line else { break };
                    if send.send(line).is_err() {
                        break;
                    }
                }
            });
            let worker = Self { child, input, lines, reader: Some(reader) };
            assert_eq!(worker.lines.recv_timeout(Duration::from_secs(30)).unwrap(), "ready");
            worker
        }

        fn query(&mut self, n: i64) -> i64 {
            let input = self.input.as_mut().unwrap();
            writeln!(input, "{n}").unwrap();
            input.flush().unwrap();
            self.lines.recv_timeout(Duration::from_secs(30)).unwrap().parse().unwrap()
        }
    }

    impl Drop for Worker {
        fn drop(&mut self) {
            self.input.take();
            if self.child.wait_timeout(Duration::from_secs(2)).ok().flatten().is_none() {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
            if let Some(reader) = self.reader.take() {
                let _ = reader.join();
            }
        }
    }

    fn measure(bencher: Bencher, n: i64, backend: &str, build: bool) {
        let directory = tempfile::tempdir().unwrap();
        let mode = if build { "build" } else { "lookup" };
        let command = match backend {
            "fai" => {
                installed().require_release();
                let path = directory.path().join("tree");
                Source::new(&tree::fai_worker(build)).build(&path);
                Command::new(path)
            }
            "rust_binary" | "rust_btree" => {
                let mut command = Command::new(env!("CARGO_BIN_EXE_tree-baseline"));
                command.args([if backend == "rust_binary" { "binary" } else { "btree" }, mode]);
                command
            }
            _ => {
                let Some(path) = fai_bench::ocaml::tree_baseline() else { return };
                let mut command = Command::new(path);
                command.args([if backend == "ocaml_binary" { "binary" } else { "map" }, mode]);
                command
            }
        };
        let mut worker = Worker::start(command);
        let expected = tree::expected(n);
        assert_eq!(worker.query(n), expected);
        bencher.bench_local(|| assert_eq!(worker.query(divan::black_box(n)), expected));
    }

    macro_rules! cases {
        ($module:ident, $build:literal) => {
            mod $module {
                use super::*;
                #[divan::bench(args = QUERIES)]
                fn fai_binary(b: Bencher, n: i64) {
                    measure(b, n, "fai", $build);
                }
                #[divan::bench(args = QUERIES)]
                fn rust_binary(b: Bencher, n: i64) {
                    measure(b, n, "rust_binary", $build);
                }
                #[divan::bench(args = QUERIES)]
                fn rust_btree_map(b: Bencher, n: i64) {
                    measure(b, n, "rust_btree", $build);
                }
                #[divan::bench(args = QUERIES)]
                fn ocaml_binary(b: Bencher, n: i64) {
                    measure(b, n, "ocaml_binary", $build);
                }
                #[divan::bench(args = QUERIES)]
                fn ocaml_map(b: Bencher, n: i64) {
                    measure(b, n, "ocaml_map", $build);
                }
            }
        };
    }
    cases!(build_lookup, true);
    cases!(lookup_only, false);
}
