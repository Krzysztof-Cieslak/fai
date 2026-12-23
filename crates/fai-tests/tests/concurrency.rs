//! Concurrency end-to-end tests.
//!
//! A program that uses the `Concurrency` capability is compiled in the
//! concurrency-gated mode (branchful reference counting, runtime allocation) and
//! runs on the M:N scheduler with `main` as the root task. These run programs
//! in-process through the JIT (`jit_run_program`), capturing console output and
//! asserting a clean, **leak-free** exit (the runtime's exit-time live-object
//! check returns 70 on a leak, after the scheduler quiesces).

use std::sync::Mutex;

use fai_db::Db;
use indoc::indoc;

#[path = "support/client.rs"]
mod client;

/// Serializes these tests: the console-capture sink, the live-object counter, and
/// the scheduler are process-global, so two captures running at once on the test
/// binary's threads (under `cargo test`) would clobber each other. (Under nextest,
/// each test is its own process and the lock is trivially uncontended.)
static SERIAL: Mutex<()> = Mutex::new(());

const LOCAL_TASK: &str = indoc! {r#"
    module Prog
    public main : Runtime -> Unit / { Console, Concurrency }
    let main rt =
      let c = rt.concurrency
      let seed = 40
      let action _ = seed + 2
      let answer = c.scope (fun nursery -> c.await (c.spawn nursery action))
      rt.console.writeLine (Int.toString answer)
"#};

#[test]
fn a_local_task_captured_by_a_scope_survives_worker_serialization() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Prog.fai".into(), LOCAL_TASK.into());
    let built = fai_driver::build_run_bundle(&db, db.source_file(id).unwrap());
    let bundle = built.bundle.unwrap_or_else(|| panic!("{:?}", built.diagnostics));
    let bytes = serde_json::to_vec(&bundle).unwrap();
    let bundle = fai_driver::bundle_from_slice(&bytes).unwrap();
    fai_runtime::capture_start();
    let code = fai_driver::jit_run_bundle(&bundle);
    assert_eq!((code, fai_runtime::capture_take()), (0, "42\n".to_owned()));
}

#[test]
fn a_native_scope_can_spawn_an_integer_returning_local_function() {
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Prog.fai".into(), LOCAL_TASK.into());
    let dir = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(dir.path().join("local")).unwrap();
    let built = fai_driver::build_native(&db, db.source_file(id).unwrap(), &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let output = std::process::Command::new(built.artifact.unwrap())
        .env("FAI_WORKERS", "2")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"42\n");
}

/// Compiles and JIT-runs `src` (a self-contained program), returning its captured
/// stdout and exit code.
fn run(src: &str) -> (String, i32) {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Prog.fai".into(), src.to_owned());
    let file = db.source_file(id).unwrap();

    fai_runtime::capture_start();
    let outcome = fai_driver::jit_run_program(&db, file);
    let out = fai_runtime::capture_take();
    (out, outcome.exit_code)
}

#[test]
fn generic_ownership_keeps_shared_boxes_and_skips_immediate_and_static_values() {
    let src = indoc! {r#"
        module Prog

        public twice : 'a -> 'a * 'a
        let twice x = (x, x)

        public choose : Bool -> 'a -> 'a -> 'a
        let choose c x y = if c then x else y

        let read x =
          let (a, b) = twice x
          choose true a b

        public main : Runtime -> Unit / { Concurrency, Console }
        let main r =
          let heap = Int.toString 42
          let words = [| "literal", heap |]
          let wide = 9223372036854775807
          let (a, b) = Async.parallel2 r.concurrency
            (fun _ -> read (Array.unsafeGet 1 words) ++ read (Array.unsafeGet 0 words))
            (fun _ -> read wide + read 1)
          r.console.writeLine (a ++ ":" ++ Int.toString b ++ ":" ++ heap)
    "#};
    assert_eq!(run(src), ("42literal:-9223372036854775808:42\n".into(), 0));
}

#[test]
fn concurrent_niche_projection_preserves_the_option_and_standard_payload() {
    let src = indoc! {r#"
        module Prog

        public extract : 'a -> Option 'a -> 'a * Option 'a
        let extract fallback opt =
          match opt with
          | None -> (fallback, opt)
          | Some x -> (x, opt)

        public main : Runtime -> Unit / { Concurrency, Console }
        let main r =
          let wide = 9223372036854775807
          let (a, b) = Async.parallel2 r.concurrency
            (fun _ -> extract 0 (Some wide))
            (fun _ -> extract 7 None)
          let ok = a = (wide, Some wide) && b = (7, None) && extract 0 (Some 5) = (5, Some 5)
          r.console.writeLine (if ok then "ok" else "wrong")
    "#};
    assert_eq!(run(src), ("ok\n".into(), 0));
}

#[test]
fn shared_capturing_and_partial_callbacks_keep_their_environments() {
    let src = indoc! {r#"
        module Prog

        public loop : (String -> String) -> Int -> String -> String
        let loop f n s = if n <= 0 then s else loop f (n - 1) (f s)

        let prepend prefix text = prefix ++ text

        public main : Runtime -> Unit / { Concurrency, Console }
        let main r =
          let suffix = Int.toString 7
          let append = fun s -> s ++ suffix
          let partial = prepend suffix
          let (a, b) = Async.parallel2 r.concurrency
            (fun _ -> loop append 3 "a")
            (fun _ -> loop partial 3 "b")
          r.console.writeLine (a ++ ":" ++ b ++ ":" ++ append (partial "c"))
    "#};
    assert_eq!(run(src), ("a777:777b:7c7\n".into(), 0));
}

#[test]
fn concurrent_immortal_comparator_preserves_wrapping_and_boxed_inputs() {
    let src = indoc! {r#"
        module Prog

        public count : (Int -> Int -> Int) -> Int -> List Int -> Int
        let count cmp n xs =
          match xs with
          | [] -> n
          | x :: tail ->
            if cmp x 1 <= 0 then count cmp (n + 1) tail else count cmp n tail

        public main : Runtime -> Unit / { Concurrency, Console }
        let main r =
          let xs = [-9223372036854775808, -5, 1, 2, 9223372036854775807]
          let (a, b) = Async.parallel2 r.concurrency
            (fun _ -> count (fun x y -> x - y) 0 xs)
            (fun _ -> count (fun x y -> y - x) 0 xs)
          r.console.writeLine (Int.toString a ++ ":" ++ Int.toString b)
    "#};
    assert_eq!(run(src), ("2:4\n".into(), 0));
}

#[test]
fn native_static_callback_preserves_effect_order_across_suspensions() {
    let src = indoc! {r#"
        module Prog

        let step x =
          let _ = stdClock.sleep 1
          let _ = stdConsole.writeLine (Int.toString x)
          x + 1

        public loop : (Int -> Int / 'e) -> Int -> Int -> Int / 'e
        let loop f n x = if n <= 0 then x else loop f (n - 1) (f x)

        public main : Runtime -> Unit / { Concurrency, Console, Clock }
        let main r =
          let result = r.concurrency.scope (fun _ -> loop step 3 0)
          r.console.writeLine (Int.toString result)
    "#};
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("Prog.fai".into(), src.to_owned());
    let directory = tempfile::tempdir().unwrap();
    let path = camino::Utf8PathBuf::from_path_buf(directory.path().join("callback")).unwrap();
    let built = fai_driver::build_native(&db, db.source_file(id).unwrap(), &path);
    assert!(built.ok, "{:?}", built.diagnostics);
    let result = std::process::Command::new(built.artifact.unwrap())
        .env("FAI_WORKERS", "2")
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(result.stdout, b"0\n1\n2\n3\n");
}

#[test]
fn overapplied_static_callback_still_applies_the_remaining_argument() {
    let src = indoc! {r#"
        module Prog

        let curried x = fun y -> x + y
        let loop f n x = if n <= 0 then x else loop f (n - 1) (f x 2)

        public main : Runtime -> Unit / { Concurrency, Console }
        let main r =
          let result = r.concurrency.scope (fun _ -> loop curried 3 1)
          r.console.writeLine (Int.toString result)
    "#};
    assert_eq!(run(src), ("7\n".into(), 0));
}

#[test]
fn fan_out_await_combines_immediate_results() {
    // Two tasks compute immediates; the scope joins them. Nothing boxed is shared,
    // exercising the scheduler + root-task entry + the gated (but here trivial) RC.
    let src = indoc! {r#"
        module Prog

        body : { concurrency : Concurrency | _ } -> Nursery -> Int / { Concurrency }
        let body env nursery =
          let ta = env.concurrency.spawn nursery (fun u -> 6)
          let tb = env.concurrency.spawn nursery (fun u -> 8)
          env.concurrency.await ta + env.concurrency.await tb

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          runtime.console.writeLine (Int.toString (runtime.concurrency.scope (body runtime)))
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    assert_eq!(out, "14\n");
}

#[test]
fn parallel_maps_retain_shared_array_elements() {
    let src = indoc! {r#"
        module Prog

        body : Runtime -> Array String -> Nursery -> Unit / { Concurrency, Console }
        let body r xs nursery =
          let a = r.concurrency.spawn nursery (fun u -> Array.map (fun s -> s ++ "1") xs)
          let b = r.concurrency.spawn nursery (fun u -> Array.map (fun s -> s ++ "2") xs)
          let left = r.concurrency.await a
          let right = r.concurrency.await b
          r.console.writeLine (String.joinArray "," left ++ ";" ++ String.joinArray "," right ++ ";" ++ String.joinArray "," xs)

        public main : Runtime -> Unit / { Concurrency, Console }
        let main r =
          let xs = [| "a", "b" |]
          r.concurrency.scope (body r xs)
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    assert_eq!(out, "a1,b1;a2,b2;a,b\n");
}

#[test]
fn parallel_hash_reads_keep_borrowed_slots_live() {
    let source = "module Prog\nlet read d u = HashDict.getOr 0 1 d + HashDict.getOr 0 2 d\nbody : Runtime -> HashDict Int Int -> Nursery -> Unit / { Concurrency, Console }\nlet body r d nursery =\n  let a = r.concurrency.spawn nursery (read d)\n  let b = r.concurrency.spawn nursery (read d)\n  r.console.writeLine (Int.toString (r.concurrency.await a + r.concurrency.await b))\npublic main : Runtime -> Unit / { Concurrency, Console }\nlet main r = r.concurrency.scope (body r (HashDict.fromList [(1, 10), (2, 20)]))\n";
    assert_eq!(run(source), ("60\n".into(), 0));
}

#[test]
fn awaited_boxed_result_crosses_tasks() {
    // The task builds a `String` and returns it; it crosses back to the awaiter's
    // worker (marked shared, atomic reference counting) and is printed — exercising
    // the thread-safe reference counting of a value shared across tasks.
    let src = indoc! {r#"
        module Prog

        body : { concurrency : Concurrency | _ } -> Nursery -> String / { Concurrency }
        let body env nursery =
          let t = env.concurrency.spawn nursery (fun u -> "hello from a task")
          env.concurrency.await t

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          runtime.console.writeLine (runtime.concurrency.scope (body runtime))
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    assert_eq!(out, "hello from a task\n");
}

#[test]
fn string_bearing_reuse_entry_reachable_under_concurrency_compiles() {
    // Regression: `Int.fromString` reaches `Int.parseDigitsFrom`, a definition that
    // both contains a string literal and gets a reuse-token entry. Reachable from two
    // spawned thunks (so the concurrency-gated JIT compiles it), the in-process JIT
    // once defined that string twice — the primary entry and the reuse entry shared a
    // local-data prefix in the single JIT module — and panicked with a
    // `DuplicateDefinition`. The reuse entry now names its local data under a distinct
    // prefix, so the two coexist.
    let src = indoc! {r#"
        module Prog

        parseNum : Int -> Int
        let parseNum n =
          match Int.fromString (Int.toString n) with
          | Some v -> v
          | None -> 0

        body : { concurrency : Concurrency | _ } -> Nursery -> Int / { Concurrency }
        let body env nursery =
          let a = env.concurrency.spawn nursery (fun u -> parseNum 12)
          let b = env.concurrency.spawn nursery (fun u -> parseNum 30)
          env.concurrency.await a + env.concurrency.await b

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          runtime.console.writeLine (Int.toString (runtime.concurrency.scope (body runtime)))
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit (no duplicate-definition panic)");
    assert_eq!(out, "42\n");
}

#[test]
fn compact_messages_cross_tasks_without_losing_retained_children() {
    let src = indoc! {r#"
        module Prog

        send : Concurrency -> Channel (String * Int) -> String -> Int -> Unit / { Concurrency }
        let send c ch text n =
          if n <= 0 then c.close ch
          else
            let _ = c.send ch (text, n)
            send c ch text (n - 1)

        collect : Concurrency -> Channel (String * Int) -> Int -> Int / { Concurrency }
        let collect c ch sum =
          match c.recv ch with
          | None -> sum
          | Some (text, n) -> collect c ch (sum + n + String.length text)

        body : Concurrency -> Nursery -> String / { Concurrency }
        let body c nursery =
          let ch = c.channel 1
          let worker = c.spawn nursery (fun _ -> collect c ch 0)
          let text = Int.toString 42
          let _ = send c ch text 1000
          let n = c.await worker
          text ++ ":" ++ Int.toString n

        public main : Runtime -> Unit / { Concurrency, Console }
        let main r = r.console.writeLine (r.concurrency.scope (body r.concurrency))
    "#};
    assert_eq!(run(src), ("42:502500\n".into(), 0));
}

#[test]
fn channel_producer_consumer_sums() {
    // A producer (a spawned task) sends integers over a bounded channel and closes
    // it; the consumer (the scope body) sums until the channel drains. The channel
    // handle is shared between the two tasks.
    let src = indoc! {r#"
        module Prog

        produce : { concurrency : Concurrency | _ } -> Channel Int -> Unit -> Unit / { Concurrency }
        let produce env ch u =
          let a = env.concurrency.send ch 10
          let b = env.concurrency.send ch 20
          let c = env.concurrency.send ch 12
          env.concurrency.close ch

        drain : { concurrency : Concurrency | _ } -> Channel Int -> Int -> Int / { Concurrency }
        let drain env ch acc =
          match env.concurrency.recv ch with
          | None -> acc
          | Some n -> drain env ch (acc + n)

        body : { concurrency : Concurrency | _ } -> Nursery -> Int / { Concurrency }
        let body env nursery =
          let ch = env.concurrency.channel 2
          let producer = env.concurrency.spawn nursery (produce env ch)
          drain env ch 0

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          runtime.console.writeLine (Int.toString (runtime.concurrency.scope (body runtime)))
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    assert_eq!(out, "42\n");
}

#[track_caller]
fn channel_capacity_round_trip(capacity: &str) {
    let source = format!(
        r#"
        module Prog
        roundTrip : Concurrency -> Int -> Int / {{ Concurrency }}
        let roundTrip c capacity =
          let channel = c.channel capacity
          let _ = c.send channel 42
          let result = c.recv channel
          let _ = c.close channel
          Option.withDefault 0 result
        public main : Runtime -> Unit / {{ Concurrency, Console }}
        let main runtime = runtime.console.writeLine (Int.toString (roundTrip runtime.concurrency ({capacity})))
    "#
    );
    assert_eq!(run(&source), ("42\n".into(), 0));
}

#[test]
fn zero_channel_capacity_round_trips() {
    channel_capacity_round_trip("0");
}
#[test]
fn negative_channel_capacity_round_trips() {
    channel_capacity_round_trip("-1");
}
#[test]
fn minimum_channel_capacity_is_consumed_without_a_leak() {
    channel_capacity_round_trip("0 - 9223372036854775807 - 1");
}
#[test]
fn maximum_channel_capacity_is_consumed_without_a_leak() {
    channel_capacity_round_trip("9223372036854775807");
}
#[test]
fn first_boxed_channel_capacity_round_trips() {
    channel_capacity_round_trip("4611686018427387904");
}
#[test]
fn largest_immediate_channel_capacity_round_trips() {
    channel_capacity_round_trip("4611686018427387903");
}

#[test]
fn closing_a_full_channel_lets_its_producer_scope_finish() {
    let src = indoc! {r#"
        module Prog
        body : Concurrency -> Nursery -> Int / { Concurrency }
        let body c nursery =
          let ch = c.channel 1
          let _ = c.send ch 11
          let sender = c.spawn nursery (fun u -> c.send ch 22)
          let _ = c.close ch
          let _ = c.await sender
          let first = c.recv ch
          let _ = c.send ch 33
          match c.recv ch with
          | None -> Option.withDefault 0 first
          | Some unexpected -> unexpected
        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          runtime.console.writeLine (Int.toString (runtime.concurrency.scope (body runtime.concurrency)))
    "#};
    let (out, code) = run(src);
    assert_eq!((out.as_str(), code), ("11\n", 0));
}

#[test]
fn cancelling_a_receiver_keeps_the_channel_live() {
    let src = indoc! {r#"
        module Prog
        receive : Concurrency -> Channel Int -> Unit -> Int / { Concurrency }
        let receive c ch u = Option.withDefault (-1) (c.recv ch)
        body : Concurrency -> Nursery -> Int / { Concurrency }
        let body c nursery =
          let ch = c.channel 1
          let live = c.spawn nursery (receive c ch)
          let cancelled = c.spawn nursery (receive c ch)
          let _ = c.cancel cancelled
          let _ = c.await cancelled
          let _ = c.send ch 42
          c.await live
        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          runtime.console.writeLine (Int.toString (runtime.concurrency.scope (body runtime.concurrency)))
    "#};
    let (out, code) = run(src);
    assert_eq!((out.as_str(), code), ("42\n", 0));
}

#[test]
fn cancelling_a_sender_keeps_the_channel_live() {
    let src = indoc! {r#"
        module Prog
        send : Concurrency -> Channel Int -> Int -> Unit -> Unit / { Concurrency }
        let send c ch value u = c.send ch value
        body : Concurrency -> Nursery -> Int / { Concurrency }
        let body c nursery =
          let ch = c.channel 1
          let _ = c.send ch 7
          let live = c.spawn nursery (send c ch 42)
          let cancelled = c.spawn nursery (send c ch 99)
          let _ = c.cancel cancelled
          let _ = c.await cancelled
          let _ = c.recv ch
          let _ = c.await live
          Option.withDefault (-1) (c.recv ch)
        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          runtime.console.writeLine (Int.toString (runtime.concurrency.scope (body runtime.concurrency)))
    "#};
    let (out, code) = run(src);
    assert_eq!((out.as_str(), code), ("42\n", 0));
}

#[test]
fn aot_built_concurrent_program_runs() {
    // The full AOT path: `fai build` (isolated to a temp dir, so only this program
    // and the embedded std load) produces a native binary whose `main` runs as the
    // scheduler root task (`fai_run_main_concurrent`), linking the scheduler into
    // the runtime archive. Confirms the produced executable runs and exits cleanly.
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let src = indoc! {r#"
        module Prog

        body : { concurrency : Concurrency | _ } -> Nursery -> String / { Concurrency }
        let body env nursery =
          let t = env.concurrency.spawn nursery (fun u -> "concurrent build works")
          env.concurrency.await t

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          runtime.console.writeLine (runtime.concurrency.scope (body runtime))
    "#};

    let dir = std::env::temp_dir().join(format!("fai-conc-aot-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("Prog.fai"), src).unwrap();
    let exe = dir.join("prog");

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = client::run(
        [
            "fai",
            "build",
            "--no-daemon",
            "-C",
            dir.to_str().unwrap(),
            "Prog.fai",
            "--out",
            exe.to_str().unwrap(),
        ],
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0, "AOT build failed: {}", String::from_utf8_lossy(&err));

    let produced = exe.with_extension(std::env::consts::EXE_EXTENSION);
    let run = std::process::Command::new(&produced).output().unwrap();
    assert_eq!(run.status.code(), Some(0), "the concurrent binary should exit cleanly");
    assert_eq!(String::from_utf8_lossy(&run.stdout), "concurrent build works\n");
}

#[test]
fn fan_out_many_tasks_sum_of_squares() {
    // Spawn a task per list element (via `List.map`, which forwards `Concurrency`),
    // then fold the awaits — exercising many tasks and effect propagation through
    // the standard combinators.
    let src = indoc! {r#"
        module Prog

        squares : { concurrency : Concurrency | _ } -> Nursery -> List Int -> List (Task Int) / { Concurrency }
        let squares env nursery xs =
          List.map (fun x -> env.concurrency.spawn nursery (fun u -> x * x)) xs

        sumTasks : { concurrency : Concurrency | _ } -> List (Task Int) -> Int / { Concurrency }
        let sumTasks env tasks = List.foldl (fun acc t -> acc + env.concurrency.await t) 0 tasks

        body : { concurrency : Concurrency | _ } -> Nursery -> Int / { Concurrency }
        let body env nursery =
          sumTasks env (squares env nursery [1, 2, 3, 4, 5, 6, 7, 8, 9, 10])

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          runtime.console.writeLine (Int.toString (runtime.concurrency.scope (body runtime)))
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    assert_eq!(out, "385\n");
}

#[test]
fn nested_scopes_combine() {
    // A scope whose spawned task opens its own scope, to two levels.
    let src = indoc! {r#"
        module Prog

        inner : { concurrency : Concurrency | _ } -> Nursery -> Int / { Concurrency }
        let inner env nursery =
          let a = env.concurrency.spawn nursery (fun u -> 3)
          let b = env.concurrency.spawn nursery (fun u -> 4)
          env.concurrency.await a + env.concurrency.await b

        outer : { concurrency : Concurrency | _ } -> Nursery -> Int / { Concurrency }
        let outer env nursery =
          let t = env.concurrency.spawn nursery (fun u -> env.concurrency.scope (inner env))
          env.concurrency.await t

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          runtime.console.writeLine (Int.toString (runtime.concurrency.scope (outer runtime)))
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    assert_eq!(out, "7\n");
}

#[test]
fn task_returns_a_boxed_list() {
    // A task builds a list and returns it; the list (boxed cons cells) crosses back
    // to the awaiter with atomic reference counting, then is summed.
    let src = indoc! {r#"
        module Prog

        build : { concurrency : Concurrency | _ } -> Nursery -> List Int / { Concurrency }
        let build env nursery =
          let t = env.concurrency.spawn nursery (fun u -> [10, 20, 30, 40])
          env.concurrency.await t

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          runtime.console.writeLine (Int.toString (List.sum (runtime.concurrency.scope (build runtime))))
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    assert_eq!(out, "100\n");
}

#[test]
fn structured_result_is_deterministic_across_runs() {
    // A pure fan-out/join yields the same result regardless of scheduling: run it
    // repeatedly and require identical output every time.
    let src = indoc! {r#"
        module Prog

        body : { concurrency : Concurrency | _ } -> Nursery -> Int / { Concurrency }
        let body env nursery =
          let ts = List.map (fun x -> env.concurrency.spawn nursery (fun u -> x + 1)) [1, 2, 3, 4, 5, 6, 7, 8]
          List.foldl (fun acc t -> acc + env.concurrency.await t) 0 ts

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          runtime.console.writeLine (Int.toString (runtime.concurrency.scope (body runtime)))
    "#};
    for _ in 0..16 {
        let (out, code) = run(src);
        assert_eq!(code, 0, "clean, leak-free exit");
        assert_eq!(out, "44\n", "a pure fan-out/join is deterministic");
    }
}

#[test]
fn tasks_each_write_to_the_console() {
    // Several tasks write to the (interleaved) console; output order is unspecified,
    // so assert the set of lines rather than their order. Exercises an effectful
    // (Console-using) thunk crossing to a worker.
    let src = indoc! {r#"
        module Prog

        emit : { concurrency : Concurrency, console : Console | _ } -> Nursery -> Int -> Task Unit / { Concurrency, Console }
        let emit env nursery n = env.concurrency.spawn nursery (fun u -> env.console.writeLine (Int.toString n))

        body : { concurrency : Concurrency, console : Console | _ } -> Nursery -> Unit / { Concurrency, Console }
        let body env nursery =
          let ts = List.map (emit env nursery) [1, 2, 3, 4, 5]
          List.foldl (fun acc t -> env.concurrency.await t) () ts

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime = runtime.concurrency.scope (body runtime)
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    let mut lines: Vec<&str> = out.lines().collect();
    lines.sort_unstable();
    assert_eq!(lines, vec!["1", "2", "3", "4", "5"], "every task's line appears exactly once");
}

#[test]
fn tasks_do_file_io_concurrently() {
    // Each task writes a distinct file and reads it back, returning the byte length
    // of its contents; the scope joins them. The blocking file operations run on
    // the blocking pool while the tasks park (so they never stall a worker), and
    // each task dispatches the `fs` capability from inside a spawn thunk (a
    // capability captured by a closure). Four 7-byte payloads sum to 28.
    let dir = if std::env::var_os("FAI_RETAINED_TEST").is_some() {
        // The image comparison supplies a fresh working directory to each
        // process. Keep the path embedded in the source identical.
        std::path::PathBuf::from("io")
    } else {
        std::env::temp_dir().join(format!("fai-conc-fs-{}", std::process::id()))
    };
    std::fs::create_dir_all(&dir).unwrap();
    let path = |i: usize| dir.join(format!("f{i}")).to_str().unwrap().replace('\\', "/");
    let src = format!(
        r#"module Prog

doFile : {{ fs : FileSystem | _ }} -> String -> Int / {{ FileSystem }}
let doFile env path =
  let path = Result.withDefault Path.empty (Path.fromString path)
  match env.fs.writeFile path "payload" with
  | Err e -> 0 - 1
  | Ok w ->
    match env.fs.readFile path with
    | Err e -> 0 - 2
    | Ok contents -> String.length contents

one : {{ concurrency : Concurrency, fs : FileSystem | _ }} -> Nursery -> String -> Task Int / {{ Concurrency, FileSystem }}
let one env nursery path = env.concurrency.spawn nursery (fun u -> doFile env path)

body : {{ concurrency : Concurrency, fs : FileSystem | _ }} -> Nursery -> Int / {{ Concurrency, FileSystem }}
let body env nursery =
  let ts = List.map (one env nursery) ["{}", "{}", "{}", "{}"]
  List.foldl (fun acc t -> acc + env.concurrency.await t) 0 ts

public main : Runtime -> Unit / {{ Concurrency, Console, FileSystem }}
let main runtime =
  runtime.console.writeLine (Int.toString (runtime.concurrency.scope (body runtime)))
"#,
        path(0),
        path(1),
        path(2),
        path(3),
    );
    let (out, code) = run(&src);
    assert_eq!(code, 0, "clean, leak-free exit");
    assert_eq!(out, "28\n");
}

#[test]
fn aot_concurrent_program_runs_on_a_single_worker() {
    // Forcing one worker (`FAI_WORKERS=1`) multiplexes every task onto one OS
    // thread via the green-thread scheduler; the structured result is unchanged.
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let src = indoc! {r#"
        module Prog

        body : { concurrency : Concurrency | _ } -> Nursery -> Int / { Concurrency }
        let body env nursery =
          let ts = List.map (fun x -> env.concurrency.spawn nursery (fun u -> x * 2)) [1, 2, 3, 4, 5]
          List.foldl (fun acc t -> acc + env.concurrency.await t) 0 ts

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          runtime.console.writeLine (Int.toString (runtime.concurrency.scope (body runtime)))
    "#};
    let dir = std::env::temp_dir().join(format!("fai-conc-1w-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("Prog.fai"), src).unwrap();
    let exe = dir.join("prog");

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = client::run(
        [
            "fai",
            "build",
            "--no-daemon",
            "-C",
            dir.to_str().unwrap(),
            "Prog.fai",
            "--out",
            exe.to_str().unwrap(),
        ],
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0, "AOT build failed: {}", String::from_utf8_lossy(&err));

    let produced = exe.with_extension(std::env::consts::EXE_EXTENSION);
    let run = std::process::Command::new(&produced).env("FAI_WORKERS", "1").output().unwrap();
    assert_eq!(run.status.code(), Some(0), "single-worker run should exit cleanly");
    assert_eq!(String::from_utf8_lossy(&run.stdout), "30\n");
}

// ---------------------------------------------------------------------------
// The `Async` combinator library (`std/concurrency/Async.fai`): high-level fan-out, concurrent
// map, and channel pipelines over the structured primitives. Same in-process JIT
// harness — these assert the combinators' results and a clean, leak-free exit, so
// they cover the library that the contract suite cannot (a contract may not
// reference the `Concurrency` capability the combinators require, FAI6004).
// ---------------------------------------------------------------------------

#[test]
fn async_parallel_runs_thunks_and_sums_results() {
    // `Async.parallel` spawns every thunk, awaits them all, and returns the results.
    let src = indoc! {r#"
        module Prog

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          let results = Async.parallel runtime.concurrency [(fun u -> 1), (fun u -> 2), (fun u -> 3), (fun u -> 4)]
          runtime.console.writeLine (Int.toString (List.sum results))
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    assert_eq!(out, "10\n");
}

#[test]
fn async_parallel_preserves_result_order() {
    // The results come back in the thunks' original order, even though they run
    // concurrently — joined here into a string so order is observable.
    let src = indoc! {r#"
        module Prog

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          let parts = Async.parallel runtime.concurrency [(fun u -> "a"), (fun u -> "b"), (fun u -> "c"), (fun u -> "d")]
          runtime.console.writeLine (String.join "," parts)
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    assert_eq!(out, "a,b,c,d\n", "results stay in input order despite concurrent execution");
}

#[test]
fn async_parallel2_returns_a_pair() {
    // `Async.parallel2` runs two (here same-typed) thunks concurrently, pairing them.
    let src = indoc! {r#"
        module Prog

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          let (a, b) = Async.parallel2 runtime.concurrency (fun u -> 6) (fun u -> 8)
          runtime.console.writeLine (Int.toString (a + b))
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    assert_eq!(out, "14\n");
}

#[test]
fn async_parallel3_returns_a_triple() {
    // `Async.parallel3` runs three thunks concurrently, returning a triple.
    let src = indoc! {r#"
        module Prog

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          let (a, b, c) = Async.parallel3 runtime.concurrency (fun u -> 3) (fun u -> 4) (fun u -> 5)
          runtime.console.writeLine (Int.toString (a + b + c))
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    assert_eq!(out, "12\n");
}

#[test]
fn async_map_concurrent_preserves_order() {
    // A concurrent `List.map`: one task per element, results collected in order.
    let src = indoc! {r#"
        module Prog

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          let parts = Async.mapConcurrent runtime.concurrency (fun x -> Int.toString (x * x)) [1, 2, 3, 4, 5]
          runtime.console.writeLine (String.join "," parts)
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    assert_eq!(out, "1,4,9,16,25\n");
}

#[test]
fn async_iter_concurrent_runs_an_effect_per_element() {
    // `Async.iterConcurrent` runs an effectful function on each element for its side
    // effects, discarding results. Console order is unspecified, so assert the set
    // of lines (mirrors `tasks_each_write_to_the_console`).
    let src = indoc! {r#"
        module Prog

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          Async.iterConcurrent runtime.concurrency (fun n -> runtime.console.writeLine (Int.toString n)) [1, 2, 3, 4, 5]
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    let mut lines: Vec<&str> = out.lines().collect();
    lines.sort_unstable();
    assert_eq!(lines, vec!["1", "2", "3", "4", "5"], "every element's effect runs exactly once");
}

#[test]
fn async_pipe_streams_producer_to_consumer() {
    // `Async.pipe` runs `Async.produceList` (send each item, then close) concurrently
    // with a consumer that drains the channel via `Async.collect`. Capacity 4 with 7
    // items forces backpressure, so a blocked, parked sender is exercised too.
    let src = indoc! {r#"
        module Prog

        consume : Concurrency -> Channel Int -> Int / { Concurrency }
        let consume c ch = List.sum (Async.collect c ch)

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          let total = Async.pipe runtime.concurrency 4 (Async.produceList runtime.concurrency [1, 2, 3, 4, 5, 6, 7]) (consume runtime.concurrency)
          runtime.console.writeLine (Int.toString total)
    "#};
    let (out, code) = run(src);
    assert_eq!(code, 0, "clean, leak-free exit");
    assert_eq!(out, "28\n");
}

#[test]
fn async_combinators_are_deterministic_across_runs() {
    // Pure fan-out via the combinators yields the same result regardless of
    // scheduling: run repeatedly and require identical output every time.
    let src = indoc! {r#"
        module Prog

        public main : Runtime -> Unit / { Concurrency, Console }
        let main runtime =
          let squares = Async.mapConcurrent runtime.concurrency (fun x -> x * x) [1, 2, 3, 4, 5, 6, 7, 8]
          runtime.console.writeLine (Int.toString (List.sum squares))
    "#};
    for _ in 0..16 {
        let (out, code) = run(src);
        assert_eq!(code, 0, "clean, leak-free exit");
        assert_eq!(out, "204\n", "a pure concurrent map/sum is deterministic");
    }
}
