//! End-to-end JIT tests: compile small programs and run them, asserting their
//! console output and a clean (leak-free) exit.
//!
//! The leak-free exit and the allocation-count assertions rely on the runtime's
//! counters, which are compiled in only under `debug_assertions` — so these tests
//! are meaningful only in a debug build (the default for `cargo test`).

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};

use fai_core::fuse_def;
use fai_core::ir::LoweredDef;
use fai_db::{Db, FaiDatabase, SourceFile};
use fai_rc::{BorrowSig, rc, rc_lowered};
use fai_resolve::{DefId, module_name};
use fai_runtime as rt;
use fai_span::SourceId;
use fai_syntax::Symbol;
use indoc::{formatdoc, indoc};

use crate::jit_run;

// The runtime's console sink and live-object counter are process-global.
static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The native calling-convention shape of `def` (which parameters/result are
/// unboxed floats), derived from its signature — the test-harness analogue of the
/// driver's `abi_of`. `nparams` is the runtime arity (source + evidence).
fn abi_of_def(db: &FaiDatabase, def: DefId, _nparams: usize) -> fai_core::ir::FnAbi {
    (*fai_core::abi_of(db, def)).clone()
}

/// Lowers the definitions reachable from the entry file's `main` and runs it
/// through the JIT, returning `(exit_code, captured_output)`.
///
/// Only the *reachable* closure is compiled: starting at `main`, we follow each
/// definition's referenced globals transitively. The prelude is a large module,
/// so compiling all of it on every call would dominate the test cost even though
/// most programs touch only a handful of its functions.
pub(crate) fn run(src: &str) -> (i32, String) {
    let (code, out, _allocs) = run_counted(src);
    (code, out)
}

#[test]
fn numeric_literal_uses_the_inferred_float_representation() {
    let source = indoc! {r#"
        module M
        public main : Runtime -> Unit / { Console }
        let main rt =
          let _ = rt.console.writeLine (Float.toString (1 + 2.0))
          let _ = rt.console.writeLine (Float.toString (Float.sqrt 9))
          let _ = rt.console.writeLine (Float.toString (Array.unsafeGet 0 [| 5, 6.0 |]))
          rt.console.writeLine (Int.toString (Float.toBits (-0)))
    "#};
    assert_eq!(run(source), (0, "3.0\n3.0\n5.0\n-9223372036854775808\n".into()));
}

#[test]
fn numeric_literal_uses_the_signed_word_before_binary64_rounding() {
    let source = indoc! {r#"
        module M
        public main : Runtime -> Unit / { Console }
        let main rt =
          let _ = rt.console.writeLine (Float.toString 0xffffffffffffffff)
          rt.console.writeLine (Float.toString 9007199254740993)
    "#};
    assert_eq!(run(source), (0, "-1.0\n9007199254740992.0\n".into()));
}

#[test]
fn row_evidence_follows_parameter_identity_under_reversed_use() {
    let source = indoc! {r#"
        module M
        let combine p q = q.x * 10 + p.x
        public main : Runtime -> Unit / { Console }
        let main rt =
          rt.console.writeLine (Int.toString (combine { a = 100, x = 2 } { x = 4, z = 11 }))
    "#};
    assert_eq!(run(source), (0, "42\n".into()));
}

#[test]
fn row_evidence_keeps_the_same_arity_for_partial_application_and_entry() {
    let source = indoc! {r#"
        module M
        let step e state item =
          if item.op then
            { n = state.n + e.a + e.b, items = { item with op = false } :: state.items }
          else
            { state with items = item :: state.items }
        public main : Runtime -> Unit / { Console }
        let main rt =
          let f = step { a = 20, b = 22, c = true }
          let result = List.foldl f { n = 0, items = [] } [{ id = 1, op = true }]
          rt.console.writeLine (Int.toString result.n)
    "#};
    assert_eq!(run(source), (0, "42\n".into()));
}

#[test]
fn parameter_pattern_returns_swapped_owned_fields() {
    let src = indoc! {r#"
        module M
        let swap (x, y) = (y, x)
        public main : Runtime -> Unit / { Console }
        let main r =
          let (a, b) = swap (Int.toString 42, Int.toString 7)
          r.console.writeLine (a ++ b)
    "#};
    assert_eq!(run(src), (0, "742\n".into()));
}

#[test]
fn parameter_pattern_in_a_lifted_function_keeps_only_outer_captures() {
    let src = indoc! {r#"
        module M
        let make n = fun (a, b) -> n + a + b
        public main : Runtime -> Unit / { Console }
        let main r =
          let f = make 3
          r.console.writeLine (Int.toString (f (10, 29)))
    "#};
    assert_eq!(run(src), (0, "42\n".into()));
}

#[test]
fn parameter_pattern_uses_canonical_row_offsets() {
    let src = indoc! {r#"
        module M
        let select { z, c | _ } = c ++ z
        public main : Runtime -> Unit / { Console }
        let main r =
          r.console.writeLine (select { a = true, c = "first", n = 100, z = "last" })
    "#};
    assert_eq!(run(src), (0, "firstlast\n".into()));
}

#[test]
fn parameter_pattern_destructures_a_nested_float_pair() {
    let src = indoc! {r#"
        module M
        pair : Float * Float -> Float
        let pair (x, y) = x + y
        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Float.toString (pair (1.25, 2.5)))
    "#};
    assert_eq!(run(src), (0, "3.75\n".into()));
}

#[test]
fn inlined_scalar_result_preserves_float_equality_in_both_positions() {
    let source = indoc! {r#"
        module M
        let id x = x
        public main : Runtime -> Unit / { Console }
        let main r =
          let payload = Float.fromBits 0x7ff800000000007b
          let equal = payload = id payload && id 1.0 = 1.0 && id (-0.0) <> 0.0
          r.console.writeLine (if equal then "yes" else "no")
    "#};
    assert_eq!(run(source), (0, "yes\n".into()));
}

#[test]
fn inlined_scalar_result_preserves_float_order_and_payloads() {
    let source = indoc! {r#"
        module M
        let choose b x y = if b then x else y
        public main : Runtime -> Unit / { Console }
        let main r =
          let x = Float.fromBits 0x7ff800000000007b
          let y = Float.fromBits 0x7ff800000000007c
          let _ = r.console.writeLine (Int.toString (compare x (choose false y x)))
          r.console.writeLine (Int.toString (compare (choose true y x) x))
    "#};
    assert_eq!(run(source), (0, "0\n1\n".into()));
}

#[test]
fn inlined_scalar_result_preserves_raw_and_full_width_int_comparisons() {
    let source = indoc! {r#"
        module M
        let id x = x
        public main : Runtime -> Unit / { Console }
        let main r =
          let large = 9223372036854775807
          let equal = id 37 = 37 && compare (id 37) 37 = 0 && id large = large
          r.console.writeLine (if equal then "yes" else "no")
    "#};
    assert_eq!(run(source), (0, "yes\n".into()));
}

#[test]
fn inlined_scalar_result_preserves_float_hashes() {
    let source = indoc! {r#"
        module M
        let id x = x
        public main : Runtime -> Unit / { Console }
        let main r =
          let x = Float.fromBits 0x7ff800000000007b
          r.console.writeLine (if Prim.hash (id x) = Prim.hash x then "yes" else "no")
    "#};
    assert_eq!(run_std(source), (0, "yes\n".into()));
}

#[test]
fn inlined_generic_float_pattern_releases_its_boundary_box() {
    let source = "module M\nlet read value =\n  match value with\n  | (_ as result) -> result\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Float.toString (read 3.5))\n";
    assert_eq!(run(source), (0, "3.5\n".into()));
}

#[test]
fn inlined_float_constructor_match_releases_its_scrutinee() {
    let source = "module M\ntype Wrapped = | Wrapped Float\nlet read wrapped =\n  match wrapped with\n  | Wrapped value -> value\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Float.toString (read (Wrapped 3.5)))\n";
    assert_eq!(run(source), (0, "3.5\n".into()));
}

/// As [`run`], but also returns the number of heap allocations performed during
/// execution (for reuse measurement).
pub(crate) fn run_counted(src: &str) -> (i32, String, i64) {
    let (code, out, allocs, _closures, _paps) = run_all_counted(src);
    (code, out, allocs)
}

/// As [`run`], but also returns the number of closure cells heap-allocated (a
/// non-capturing lambda shares an immortal static closure and allocates none, so
/// this isolates the closures that were *not* elided).
pub(crate) fn run_closure_counted(src: &str) -> (i32, String, i64) {
    let (code, out, _allocs, closures, _paps) = run_all_counted(src);
    (code, out, closures)
}

/// As [`run`], but also returns the number of partial-application cells
/// heap-allocated (a non-escaping under-application stack-allocates and is not
/// counted), isolating the partial applications that were *not* elided.
pub(crate) fn run_pap_counted(src: &str) -> (i32, String, i64) {
    let (code, out, _allocs, _closures, paps) = run_all_counted(src);
    (code, out, paps)
}

/// JIT-runs `src` added at a `<std>/…` path, so its body may reach the
/// prelude-private `Prim.*` intrinsics (e.g. `Prim.hash`), returning
/// `(exit_code, output)`.
pub(crate) fn run_std(src: &str) -> (i32, String) {
    let (code, out, _allocs, _closures, _paps) =
        run_all_counted_at("<std>/M.fai", src, fai_db::SourceOrigin::StandardLibrary);
    (code, out)
}

/// Lowers and JIT-runs `src`, returning `(exit_code, output, allocations,
/// closure_allocations, pap_allocations)`.
fn run_all_counted(src: &str) -> (i32, String, i64, i64, i64) {
    run_all_counted_at("M.fai", src, fai_db::SourceOrigin::User)
}

/// As [`run_all_counted`], but adds the entry source at `path` — pass a `<std>/…`
/// path for a program that reaches the prelude-private `Prim.*` intrinsics.
fn run_all_counted_at(
    path: &str,
    src: &str,
    origin: fai_db::SourceOrigin,
) -> (i32, String, i64, i64, i64) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source_with_origin(path.into(), src.to_owned(), origin);
    let user = db.source_file(id).unwrap();
    assert_checked(&db, user);

    // Resolve every source id to its file and module label up front — this is
    // cheap (no lowering or codegen) and lets us map a referenced global's
    // `DefId` back to the `SourceFile` whose definition we must lower.
    let mut files: HashMap<SourceId, SourceFile> = HashMap::new();
    let mut labels: HashMap<SourceId, String> = HashMap::new();
    for file in db.all_source_files() {
        let label =
            module_name(&db, file).map_or_else(|| "M".to_owned(), |m| m.0.as_str().to_owned());
        files.insert(file.source(&db), file);
        labels.insert(file.source(&db), label);
    }

    let entry = DefId::new(user.source(&db), Symbol::intern("main"));
    // The entry trampoline forces and applies the standard library's `Runtime`
    // value binding; it is not referenced from `main`, so seed it explicitly.
    let runtime = DefId::new(
        fai_resolve::prelude_module_file(&db).expect("prelude module").source(&db),
        Symbol::intern("defaultRuntime"),
    );

    // Lower only the definitions transitively reachable from `main`.
    let mut defs: Vec<LoweredDef> = Vec::new();
    let mut arity: HashMap<DefId, usize> = HashMap::new();
    let mut abi: HashMap<DefId, fai_core::ir::FnAbi> = HashMap::new();
    let mut borrows: HashMap<DefId, Vec<bool>> = HashMap::new();
    let mut seen: HashSet<DefId> = HashSet::new();
    let mut worklist = vec![entry, runtime];
    while let Some(def) = worklist.pop() {
        if !seen.insert(def) {
            continue;
        }
        let Some(&file) = files.get(&def.file) else { continue };
        // Synthesized deforestation loops this definition's pipelines fused to.
        // They have no source binding (so they must not be `rc`'d as a source —
        // the fused body references them as `Global`s, which the worklist would
        // otherwise pick up and compile to an empty placeholder). Mark them seen so
        // that reference is skipped, and add the reference-counted loop directly,
        // mirroring the driver's `program_fusion`.
        for fl in &fuse_def(&db, file, def.name).loops {
            if seen.insert(fl.lowered.def) {
                let rcd = rc_lowered(&db, &fl.lowered, &BorrowSig(vec![false; fl.arity]));
                arity.insert(fl.lowered.def, fl.arity);
                abi.insert(fl.lowered.def, fl.abi.clone());
                borrows.insert(fl.lowered.def, Vec::new());
                // A loop may reference an element function directly (e.g. a `Global`
                // passed to `map`), so follow its globals too. (The driver instead
                // walks the unfused body, which still names them.)
                worklist.extend(rcd.referenced_globals());
                defs.push(rcd);
            }
        }
        let lowered = rc(&db, file, def.name);
        let nparams = lowered.entry().params.len();
        arity.insert(def, nparams);
        abi.insert(def, abi_of_def(&db, def, nparams));
        borrows.insert(def, lowered.entry_borrowed.clone());
        worklist.extend(lowered.referenced_globals());
        defs.push((*lowered).clone());
    }

    let namer =
        |d: DefId| format!("fai_{}_{}", labels.get(&d.file).cloned().unwrap_or_default(), d.name);
    let arity_of = |d: DefId| arity.get(&d).copied().unwrap_or(1);
    let signature_of = |d: DefId| abi.get(&d).cloned().unwrap_or_default();
    let borrows_of = |d: DefId| borrows.get(&d).cloned().unwrap_or_default();

    let entry_of = |d: DefId| {
        files.get(&d.file).map_or_else(fai_core::BoundSig::default, |f| {
            (*fai_rc::entry_bounds(&db, *f, d.name)).clone()
        })
    };
    let result_of = |d: DefId| {
        files.get(&d.file).map_or_else(fai_core::ResultSig::default, |f| {
            (*fai_rc::result_facts(&db, *f, d.name)).clone()
        })
    };
    let bce =
        crate::Bce { entry_of: &entry_of, result_of: &result_of, shadow: false, concurrent: false };

    let _g = lock();
    rt::capture_start();
    rt::reset_allocations();
    let code =
        jit_run(&defs, entry, runtime, &namer, &arity_of, &signature_of, &borrows_of, &bce, None);
    let allocs = rt::allocations();
    let closures = rt::closure_allocations();
    let paps = rt::pap_allocations();
    let out = rt::capture_take();
    let observed = (code, out, allocs, closures, paps);
    fai_test_cases::execution(src, origin == fai_db::SourceOrigin::StandardLibrary, observed)
}

/// Lowers `def_name` from `src` (plus, for direct-call arity, the globals it
/// references) and returns the Cranelift IR text of its compiled functions
/// (entry first). For inspecting the emitted code — e.g. that a known data
/// cell's drop is inlined (a reference-count branch, hence a `brif`) rather than
/// dispatched to the runtime (a plain `fai_drop` call, no branch).
fn function_ir(src: &str, def_name: &str) -> Vec<String> {
    function_ir_at("M.fai", src, def_name, fai_db::SourceOrigin::User)
}

/// As [`function_ir`], but adds the source at `path` — pass a `<std>/…` path for a
/// definition that reaches the prelude-private `Prim.*` intrinsics.
fn function_ir_at(
    path: &str,
    src: &str,
    def_name: &str,
    origin: fai_db::SourceOrigin,
) -> Vec<String> {
    function_ir_options(path, src, def_name, origin, false, false)
}

fn function_ir_options(
    path: &str,
    src: &str,
    def_name: &str,
    origin: fai_db::SourceOrigin,
    shadow: bool,
    concurrent: bool,
) -> Vec<String> {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source_with_origin(path.into(), src.to_owned(), origin);
    let user = db.source_file(id).unwrap();

    let mut files: HashMap<SourceId, SourceFile> = HashMap::new();
    let mut labels: HashMap<SourceId, String> = HashMap::new();
    for file in db.all_source_files() {
        let label =
            module_name(&db, file).map_or_else(|| "M".to_owned(), |m| m.0.as_str().to_owned());
        files.insert(file.source(&db), file);
        labels.insert(file.source(&db), label);
    }

    let target = DefId::new(user.source(&db), Symbol::intern(def_name));
    let mut arity: HashMap<DefId, usize> = HashMap::new();
    let mut abi: HashMap<DefId, fai_core::ir::FnAbi> = HashMap::new();
    let mut borrows: HashMap<DefId, Vec<bool>> = HashMap::new();
    let mut seen: HashSet<DefId> = HashSet::new();
    let mut worklist = vec![target];
    let mut lowered = None;
    while let Some(def) = worklist.pop() {
        if !seen.insert(def) {
            continue;
        }
        let Some(&file) = files.get(&def.file) else { continue };
        // Generated loops have no source binding. The IR harness only emits
        // the target, but calls from it need each loop's real arity and ABI.
        for fl in &fuse_def(&db, file, def.name).loops {
            if seen.insert(fl.lowered.def) {
                arity.insert(fl.lowered.def, fl.arity);
                abi.insert(fl.lowered.def, fl.abi.clone());
                borrows.insert(fl.lowered.def, Vec::new());
            }
        }
        let l = rc(&db, file, def.name);
        let nparams = l.entry().params.len();
        arity.insert(def, nparams);
        abi.insert(def, abi_of_def(&db, def, nparams));
        borrows.insert(def, l.entry_borrowed.clone());
        worklist.extend(l.referenced_globals());
        if def == target {
            lowered = Some((*l).clone());
        }
    }
    let lowered = lowered.expect("target definition lowered");

    let namer =
        |d: DefId| format!("fai_{}_{}", labels.get(&d.file).cloned().unwrap_or_default(), d.name);
    let arity_of = |d: DefId| arity.get(&d).copied().unwrap_or(1);
    let signature_of = |d: DefId| abi.get(&d).cloned().unwrap_or_default();
    let borrows_of = |d: DefId| borrows.get(&d).cloned().unwrap_or_default();
    let entry_of = |d: DefId| {
        files.get(&d.file).map_or_else(fai_core::BoundSig::default, |f| {
            (*fai_rc::entry_bounds(&db, *f, d.name)).clone()
        })
    };
    let result_of = |d: DefId| {
        files.get(&d.file).map_or_else(fai_core::ResultSig::default, |f| {
            (*fai_rc::result_facts(&db, *f, d.name)).clone()
        })
    };
    let bce = crate::Bce { entry_of: &entry_of, result_of: &result_of, shadow, concurrent };
    let ir =
        crate::aot::function_ir_text(&lowered, &namer, &arity_of, &signature_of, &borrows_of, &bce);
    if fai_test_cases::enabled() {
        let fixture = origin == fai_db::SourceOrigin::StandardLibrary;
        let issues = fai_types::check_file::accumulated::<fai_db::Diag>(&db, user);
        if issues.iter().all(|issue| !issue.0.severity.is_error()) {
            fai_test_cases::native_case(
                "instructions",
                src,
                def_name,
                fixture,
                (&abi[&target], shadow, concurrent),
            );
            return fai_test_cases::instructions(src, def_name, fixture, shadow, concurrent, ir);
        } else {
            fai_test_cases::rejection(&db, user, def_name, issues.iter().map(|d| &d.0));
        }
    }
    ir
}

/// The Cranelift IR of a definition's **entry** function alone (index 0),
/// excluding the first-class bridging wrapper and any lifted lambdas — for
/// asserting the inline op shape of the body itself. (A monomorphic-`Int` register
/// function now carries a wrapper that boxes/untags at the uniform ABI boundary,
/// whose tag/box guards would otherwise pollute a whole-definition IR scan.)
fn entry_ir(src: &str, def_name: &str) -> String {
    function_ir(src, def_name).into_iter().next().expect("entry function IR")
}

/// Compile with the same inferred element types and visibility a program
/// would have after successful checking. Other IR tests deliberately exercise
/// error recovery and bypass this check.
#[track_caller]
fn assert_checked(db: &FaiDatabase, file: SourceFile) {
    let mut issues = fai_types::check_file::accumulated::<fai_db::Diag>(db, file);
    issues.extend(fai_resolve::resolve::accumulated::<fai_db::Diag>(db, file));
    issues.retain(|issue| issue.0.severity.is_error());
    assert!(issues.is_empty(), "unexpected diagnostics: {issues:?}");
}

#[track_caller]
fn checked_entry_ir(src: &str, def_name: &str) -> String {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("M.fai".into(), src.to_owned());
    assert_checked(&db, db.source_file(id).unwrap());
    entry_ir(src, def_name)
}

/// As [`entry_ir`], but adds the source at a `<std>/…` path so the definition may
/// call the prelude-private `Prim.*` intrinsics (e.g. `Prim.hash`).
fn entry_ir_std(src: &str, def_name: &str) -> String {
    function_ir_at("<std>/M.fai", src, def_name, fai_db::SourceOrigin::StandardLibrary)
        .into_iter()
        .next()
        .expect("entry function IR")
}

#[test]
fn permuted_float_array_reads_have_no_transient_reference_counts() {
    let ir = entry_ir(
        "module M\npublic at : Int -> Array Float -> Float\nlet at i xs = Array.unsafeGet i xs + Array.unsafeGet (i + 1) xs\n",
        "at",
    );
    assert_eq!(
        ir.matches("store ").count(),
        0,
        "the borrowed array has no reference-count writes:\n{ir}"
    );
    assert_eq!(call_count(&ir), 2, "only the two bounds faults remain:\n{ir}");
}

#[test]
fn permuted_int_array_reads_have_no_transient_reference_counts() {
    let ir = entry_ir(
        "module M\npublic at : Int -> Array Int -> Int\nlet at i xs = Array.unsafeGet i xs + Array.unsafeGet (i + 1) xs\n",
        "at",
    );
    assert_eq!(
        ir.matches("store ").count(),
        0,
        "the borrowed array has no reference-count writes:\n{ir}"
    );
    assert_eq!(call_count(&ir), 2, "only the two bounds faults remain:\n{ir}");
}

#[test]
fn binary_search_keeps_both_bounds_and_the_result_raw() {
    let ir = entry_ir_std(
        "module M\npublic scan : Bytes -> Bytes -> Int -> Int -> Int\nlet scan b pattern first last = Prim.bytesFind b pattern first last\n",
        "scan",
    );
    assert_eq!(call_count(&ir), 1, "only the borrowed search remains:\n{ir}");
    assert!(!ir.contains("sadd_overflow"), "bounds should not be tagged:\n{ir}");
}

#[test]
fn utf8_search_borrows_the_pattern_and_passes_raw_bounds() {
    let ir = entry_ir_std(
        "module M\npublic scan : Bytes -> String -> Int -> Int -> Int\nlet scan b pattern first last = Prim.bytesFindUtf8 b pattern first last\n",
        "scan",
    );
    assert_eq!(call_count(&ir), 1, "one search without integer boxing:\n{ir}");
}

#[test]
fn byte_span_borrows_the_final_class_operand_and_preserves_raw_bounds() {
    let ir = entry_ir_std(
        "module M\npublic scan : Bytes -> Int -> Int -> (Int * Int * Int * Int) -> Int\nlet scan b first last mask = Prim.bytesSpan b first last mask\n",
        "scan",
    );
    assert_eq!(call_count(&ir), 1, "one span without integer boxing:\n{ir}");
}

#[test]
fn utf8_byte_reader_needs_no_buffer_conversion_or_boxing() {
    let ir = entry_ir_std(
        "module M\npublic read : String -> Int -> Int\nlet read text i = Prim.stringByteAt text i\n",
        "read",
    );
    assert!(ir.contains("uload8.i64") && ir.contains("icmp ult"), "{ir}");
    assert_eq!(call_count(&ir), 0, "even out-of-range indices return a scalar:\n{ir}");
    assert!(!ir.contains("store "), "no reference count changes:\n{ir}");
}

#[test]
fn utf8_delimiter_search_borrows_text_and_passes_raw_scalars() {
    let ir = entry_ir_std(
        "module M\npublic scan : String -> Int -> Int -> Int\nlet scan s start byte = Prim.stringByteEnd s start byte\n",
        "scan",
    );
    assert_eq!(call_count(&ir), 1, "one call to the borrowed scan:\n{ir}");
    assert!(!ir.contains("store ") && !ir.contains("brif"), "{ir}");
}

#[test]
fn substring_indices_need_no_integer_boxing() {
    let ir = entry_ir(
        "module M\npublic cut : Int -> Int -> String -> String\nlet cut a b text = String.substring a b text\n",
        "cut",
    );
    assert_eq!(call_count(&ir), 1, "only the slice call remains:\n{ir}");
    assert!(!ir.contains("ishl"), "the indices stay raw:\n{ir}");
}

#[test]
fn byte_slice_indices_need_no_integer_boxing() {
    let ir = entry_ir(
        "module M\npublic cut : Int -> Int -> Bytes -> Bytes\nlet cut a b input = Bytes.slice a b input\n",
        "cut",
    );
    assert_eq!(call_count(&ir), 1, "only the slice call remains:\n{ir}");
    assert!(!ir.contains("ishl"), "the indices stay raw:\n{ir}");
}

#[test]
fn prefix_and_suffix_counts_need_no_integer_boxing() {
    let ir = entry_ir(
        "module M\npublic cut : Int -> Int -> String -> String\nlet cut a b text = String.take b (String.drop a text)\n",
        "cut",
    );
    assert_eq!(call_count(&ir), 2, "only the two slice calls remain:\n{ir}");
    assert!(!ir.contains("ishl"), "the counts stay raw:\n{ir}");
}

#[test]
fn byte_length_is_a_native_load() {
    let ir = entry_ir(
        "module M\npublic length : Bytes -> Int\nlet length bytes = Bytes.length bytes\n",
        "length",
    );
    assert_eq!(call_count(&ir), 0, "borrowed byte length needs no runtime calls:\n{ir}");
    assert!(ir.contains("load.i64"), "length is a native word load:\n{ir}");
    assert!(!ir.contains("store "), "length must not touch the reference count:\n{ir}");
}

#[test]
fn utf8_class_reads_the_string_and_four_raw_words_in_one_call() {
    let ir = entry_ir_std(
        "module M\npublic accepts : String -> Int -> Bool\nlet accepts text high = Prim.stringBytesAll text 0x8000000000000000 0x7fffffffffffffff 0 high\n",
        "accepts",
    );
    assert_eq!(call_count(&ir), 1, "only the classifier call remains:\n{ir}");
    assert!(!ir.contains("store "), "no boxing or count stores:\n{ir}");
    assert!(!ir.contains("ishl"), "native mask operands remain raw:\n{ir}");
}

#[test]
fn a_literal_reader_needs_no_reference_count_calls() {
    let ir = entry_ir(
        "module M\npublic has : String -> Bool\nlet has text = String.contains text \"needle\"\n",
        "has",
    );
    assert_eq!(call_count(&ir), 1, "only the borrowed text search remains:\n{ir}");
}

#[test]
fn concurrent_literal_readers_need_no_reference_count_calls() {
    let ir = function_ir_options(
        "M.fai",
        "module M\npublic has : String -> Bool\nlet has text = String.contains text \"needle\"\n",
        "has",
        fai_db::SourceOrigin::User,
        false,
        true,
    )
    .remove(0);
    assert_eq!(call_count(&ir), 1, "permanent literals need no concurrent drop:\n{ir}");
}

fn concurrent_entry(src: &str) -> String {
    function_ir_options("M.fai", src, "run", fai_db::SourceOrigin::User, false, true).remove(0)
}

#[test]
fn a_scheduled_unary_call_passes_its_argument_without_a_stack_array() {
    let ir = concurrent_entry("module M\npublic run : ('a -> 'b) -> 'a -> 'b\nlet run f x = f x\n");
    assert_eq!(call_count(&ir), 1, "{ir}");
    assert!(!ir.contains("stack_store") && !ir.contains("stack_addr"), "{ir}");
}

#[test]
fn a_scheduled_binary_call_keeps_the_uniform_argument_array() {
    let ir = concurrent_entry(
        "module M\npublic run : ('a -> 'b -> 'c) -> 'a -> 'b -> 'c\nlet run f x y = f x y\n",
    );
    assert_eq!(ir.matches("stack_store").count(), 2, "{ir}");
}

#[test]
fn concurrent_generic_dup_skips_immediates_before_reading_the_header() {
    let ir = concurrent_entry("module M\npublic run : 'a -> 'a * 'a\nlet run x = (x, x)\n");
    let (test, boxed) = ir.split_once("atomic_load").unwrap_or_else(|| panic!("{ir}"));
    assert!(test.contains("band_imm") && test.contains("brif"), "{ir}");
    assert!(boxed.contains("brif") && call_count(&ir) == 2, "{ir}");
}

#[test]
fn concurrent_generic_drop_guards_both_discarded_alternatives() {
    let ir = concurrent_entry(
        "module M\npublic run : Bool -> 'a -> 'a -> 'a\nlet run c x y = if c then x else y\n",
    );
    assert_eq!(ir.matches("atomic_load").count(), 2, "{ir}");
    assert_eq!(ir.matches("brif").count(), 5, "{ir}");
    assert_eq!(call_count(&ir), 2, "{ir}");
}

#[test]
fn concurrent_string_dup_checks_only_immortality() {
    let ir =
        concurrent_entry("module M\npublic run : String -> String * String\nlet run x = (x, x)\n");
    assert_eq!(ir.matches("atomic_load").count(), 1, "{ir}");
    assert_eq!(ir.matches("brif").count(), 1, "{ir}");
    assert_eq!(call_count(&ir), 1 + usize::from(!owned_pair_registers()), "{ir}");
}

#[test]
fn concurrent_array_dup_keeps_the_unconditional_runtime_call() {
    let ir = concurrent_entry(
        "module M\npublic run : Array Int -> Array Int * Array Int\nlet run x = (x, x)\n",
    );
    assert!(!ir.contains("atomic_load") && !ir.contains("brif"), "{ir}");
    assert_eq!(call_count(&ir), 1 + usize::from(!owned_pair_registers()), "{ir}");
}

#[test]
fn concurrent_loop_checks_the_unchanged_callbacks_header_atomically() {
    let ir = concurrent_entry(
        "module M\npublic run : (Int -> Int) -> Int -> Int -> Int\nlet run f n x = if n <= 0 then x else run f (n - 1) (f x)\n",
    );
    assert!(ir.contains("atomic_load") && ir.contains("call_indirect"), "{ir}");
}

#[test]
fn concurrent_match_fallthrough_keeps_the_trap_without_release_guards() {
    let ir = concurrent_entry(
        "module M\npublic run : Bool -> 'a -> 'a -> 'a\nlet run b a c = match b with | true -> a | false -> c\n",
    );
    assert!(ir.contains("trap user1"), "{ir}");
    assert_eq!(call_count(&ir), 2, "only the two reachable drops remain:\n{ir}");
}

#[test]
fn concurrent_boxed_union_dup_needs_no_header_or_tag_guard() {
    let ir = concurrent_entry(
        "module M\npublic type Pair = | Left String | Right String\npublic run : Pair -> Pair * Pair\nlet run x = (x, x)\n",
    );
    assert!(!ir.contains("atomic_load") && !ir.contains("brif"), "{ir}");
    assert_eq!(call_count(&ir), 2, "{ir}");
}

const NESTED_RESULT_TAG: &str = r#"module M
public type Token = | End | Number Int
public type Problem = | Bad Int | Empty
public choose : Int -> Result Token Problem
let choose i =
  if i = 0 then Ok End
  else if i = 1 then Err Empty
  else if i = 2 then choose 3
  else if i < 0 then Err (Bad i) else Ok (Number i)

public run : Int -> Int
let run i =
  match choose i with
  | Ok (Number n) -> n
  | Err (Bad n) -> n
  | _ -> 9
"#;

#[test]
fn nested_result_tags_borrow_the_payload_during_a_scheduled_match() {
    let ir = concurrent_entry(NESTED_RESULT_TAG);
    // Only the producer returns a value. Retains would also return a word;
    // each of the four exits still drops its owned payload.
    assert_eq!(ir.matches(" = call fn").count(), 1, "{ir}");
    assert_eq!(call_count(&ir), 5, "{ir}");
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod result_wrappers {
    use super::*;

    fn wrapper(src: &str, concurrent: bool) -> String {
        let mut functions = function_ir_options(
            "M.fai",
            src,
            "build",
            fai_db::SourceOrigin::User,
            false,
            concurrent,
        );
        assert_eq!(functions.len(), 2, "one entry and its first-class wrapper");
        functions.pop().unwrap()
    }

    #[test]
    fn an_opaque_result_uses_no_temporary_field_array() {
        let src = r#"module M
public opaque type T = | Wrapped Int
public build : Int -> Result T String
let build n = if n < 0 then Err "negative" else Ok (Wrapped n)
"#;
        let ir = wrapper(src, true);
        assert!(!ir.contains("stack_store") && !ir.contains("stack_addr"), "{ir}");
    }

    #[test]
    fn both_tuple_payloads_fit_the_compact_constructors() {
        let src = r#"module M
public build : String -> Result (String * String) (String * String * String)
let build s = if s = "" then Err (s, s, s) else Ok (s, s)
"#;
        let ir = wrapper(src, false);
        assert!(!ir.contains("stack_store") && !ir.contains("stack_addr"), "{ir}");
    }

    #[test]
    fn four_fields_obey_the_native_argument_limit() {
        let src = r#"module M
public build : String -> Result (String * Int * Bool * String) String
let build s = Ok (s, 1, true, s)
"#;
        let ir = wrapper(src, true);
        let stores = if cfg!(all(target_arch = "x86_64", target_os = "windows")) { 4 } else { 0 };
        assert_eq!(ir.matches("stack_store").count(), stores, "{ir}");
    }

    #[test]
    fn a_wide_error_spills_only_its_own_fields() {
        let src = r#"module M
public build : String -> Result Bool (String * String * String * String * String * String * String)
let build s = if s = "" then Ok false else Err (s, s, s, s, s, s, s)
"#;
        let ir = wrapper(src, true);
        assert_eq!(ir.matches("stack_store").count(), 7, "{ir}");
    }
}

#[test]
fn nested_result_tags_keep_boxed_numbers_and_nullary_fallthrough() {
    let src = format!(
        r#"{NESTED_RESULT_TAG}
public main : Runtime -> Unit / {{ Console }}
let main rt =
  let numbers = run 9223372036854775807 = 9223372036854775807 && run (-7) = -7
  rt.console.writeLine (if numbers && run 0 = 9 && run 1 = 9 then "ok" else "wrong")
"#
    );
    assert_eq!(run(&src), (0, "ok\n".into()));
}

#[test]
fn a_niche_payload_still_converts_before_a_nested_pattern() {
    let src = r#"module M
public choose : Int -> Result (Option Int) String
let choose n =
  if n = 0 then Ok None
  else if n < 0 then Err "error" else Ok (Some n)
public run : Int -> Int
let run n =
  match choose n with
  | Ok (Some v) -> v
  | Ok None -> 3
  | Err message -> String.length message
public main : Runtime -> Unit / { Console }
let main rt =
  let ok = run 0 = 3 && run (-1) = 5 && run 0x7fffffffffffffff = 0x7fffffffffffffff
  rt.console.writeLine (if ok then "ok" else "wrong")
"#;
    assert_eq!(run(src), (0, "ok\n".into()));
}

fn concurrent_unpack_ir(src: &str) -> String {
    function_ir_options("M.fai", src, "unpack", fai_db::SourceOrigin::User, false, true).remove(0)
}

#[test]
fn concurrent_single_field_consumption_needs_one_call() {
    let ir = concurrent_unpack_ir(
        "module M\npublic unpack : { text : String } -> String\nlet unpack value = value.text\n",
    );
    assert_eq!(call_count(&ir), 1, "transfer the field and release the wrapper together:\n{ir}");
}

#[test]
fn concurrent_pair_consumption_needs_one_release_before_the_callback() {
    let ir = concurrent_unpack_ir(
        "module M\npublic unpack : (String -> String -> String) -> (String * String) -> String\nlet unpack f pair = match pair with | (x, y) -> f x y\n",
    );
    assert_eq!(call_count(&ir), 2, "one transfer and one callback:\n{ir}");
}

#[test]
fn concurrent_four_field_consumption_needs_one_release_before_the_callback() {
    let ir = concurrent_unpack_ir(
        "module M\npublic unpack : (String -> String -> String -> String -> String) -> (String * String * String * String) -> String\nlet unpack f row = match row with | (a, b, c, d) -> f a b c d\n",
    );
    assert_eq!(call_count(&ir), 2, "one transfer and one callback:\n{ir}");
}

#[test]
fn concurrent_integer_field_conversion_follows_the_transfer() {
    let ir = concurrent_unpack_ir(
        "module M\npublic unpack : (Int * String * Int) -> String\nlet unpack row = match row with | (a, b, c) -> if a + c > 0 then b else \"\"\n",
    );
    // The function header can contain `windows_fastcall`. Match the first
    // direct call instruction, as in `call_count`.
    let (loads, after) = ir.split_once("call fn").unwrap_or_else(|| panic!("{ir}"));
    assert_eq!(loads.matches("load.i64").count(), 3, "load every slot first:\n{ir}");
    assert!(!loads.contains("brif"), "no conversion before transfer:\n{ir}");
    assert_eq!(after.matches("sshr_imm").count(), 2, "unbox both owned Ints:\n{ir}");
}

fn concurrent_constructor_ir(src: &str) -> String {
    function_ir_options("M.fai", src, "build", fai_db::SourceOrigin::User, false, true).remove(0)
}

#[test]
fn concurrent_closed_constructor_uses_no_allocation_calls() {
    let ir = concurrent_constructor_ir(
        "module M\npublic type T = | Empty | Row String Int Bool Char Unit\npublic build : Unit -> T\nlet build _ = Row \"λ\" 9223372036854775807 true '€' ()\n",
    );
    assert_eq!(call_count(&ir), 0, "the constructor and full-width box are static:\n{ir}");
}

#[test]
fn concurrent_signed_literals_include_wrapping_negation() {
    let ir = concurrent_constructor_ir(
        "module M\npublic build : Unit -> Int * Int * Int * Int\nlet build _ = (-1, -9223372036854775808, 0x7fffffffffffffff, 1)\n",
    );
    assert_eq!(call_count(&ir), 0, "constant tuple and wide integer slots:\n{ir}");
}

#[test]
fn concurrent_dynamic_field_prevents_a_static_constructor() {
    let ir = concurrent_constructor_ir(
        "module M\npublic type T = | Row String Int Bool\npublic build : Bool -> T\nlet build flag = Row \"x\" 1 flag\n",
    );
    assert_eq!(call_count(&ir), 1, "one constructor per invocation:\n{ir}");
}

#[test]
fn concurrent_destination_passing_keeps_writable_spine_cells() {
    let ir = concurrent_constructor_ir(
        "module M\npublic build : Int -> List Int\nlet build n = if n <= 0 then [] else 7 :: build (n - 1)\n",
    );
    assert!(ir.contains("stack_addr"), "expected a destination-passing loop:\n{ir}");
    assert!(call_count(&ir) > 0, "the next link is written into fresh storage:\n{ir}");
}

#[test]
fn concurrent_one_field_construction_passes_the_payload_in_a_register() {
    let ir = concurrent_constructor_ir(
        "module M\npublic type Box 'a = | Box 'a\npublic build : 'a -> Box 'a\nlet build x = Box x\n",
    );
    assert_eq!(call_count(&ir), 1, "{ir}");
    assert!(!ir.contains("stack_store"), "unexpected constructor spill:\n{ir}");
}

#[test]
fn concurrent_generic_pair_construction_passes_both_fields_in_registers() {
    let ir = concurrent_constructor_ir(
        "module M\npublic build : String -> 'a -> (String * 'a)\nlet build a b = (a, b)\n",
    );
    assert_eq!(call_count(&ir), 1, "{ir}");
    assert!(!ir.contains("stack_store"), "unexpected constructor spill:\n{ir}");
}

fn owned_pair_registers() -> bool {
    cfg!(any(target_arch = "aarch64", all(target_arch = "x86_64", not(target_os = "windows"))))
}

#[test]
fn concurrent_owned_pair_returns_its_fields_directly_when_supported() {
    let ir = concurrent_constructor_ir(
        "module M\npublic build : String -> Bytes -> (String * Bytes)\nlet build a b = (a, b)\n",
    );
    assert_eq!(call_count(&ir), usize::from(!owned_pair_registers()), "{ir}");
    assert_eq!(ir.contains("-> i64, i64"), owned_pair_registers(), "{ir}");
    assert!(!ir.contains("stack_store"), "unexpected constructor spill:\n{ir}");
}

#[test]
fn concurrent_pair_reconstruction_passes_the_token_and_fields_in_registers() {
    let ir = concurrent_constructor_ir(
        "module M\npublic build : (String * String) -> (String * String)\nlet build pair = match pair with | (a, b) -> (b, a)\n",
    );
    assert_eq!(call_count(&ir), 2, "one reset and one reuse:\n{ir}");
    assert!(!ir.contains("stack_store"), "unexpected reuse spill:\n{ir}");
}

#[test]
fn concurrent_float_slot_keeps_the_descriptor_constructor() {
    let ir = concurrent_constructor_ir(
        "module M\npublic build : Float -> String -> (Float * String)\nlet build a b = (a, b)\n",
    );
    assert!(ir.contains("stack_store"), "missing scalar-slot constructor:\n{ir}");
}

#[test]
fn concurrent_three_field_construction_uses_four_arguments() {
    let ir = concurrent_constructor_ir(
        "module M\npublic build : String -> Bytes -> Bool -> (String * Bytes * Bool)\nlet build a b c = (a, b, c)\n",
    );
    assert_eq!(call_count(&ir), 1, "{ir}");
    assert!(!ir.contains("stack_store"), "{ir}");
    assert!(ir.contains("= (i64, i64, i64, i64) -> i64"), "{ir}");
}

#[test]
fn concurrent_four_field_construction_respects_the_argument_register_budget() {
    let ir = concurrent_constructor_ir(
        "module M\npublic build : String -> Bytes -> Bool -> Char -> (String * Bytes * Bool * Char)\nlet build a b c d = (a, b, c, d)\n",
    );
    assert_eq!(call_count(&ir), 1, "{ir}");
    if cfg!(all(target_arch = "x86_64", target_os = "windows")) {
        assert_eq!(ir.matches("stack_store").count(), 4, "{ir}");
    } else {
        assert!(!ir.contains("stack_store"), "{ir}");
        assert!(ir.contains("= (i64, i64, i64, i64, i64) -> i64"), "{ir}");
    }
}

#[test]
fn concurrent_three_field_reuse_counts_the_token_as_an_argument() {
    let ir = concurrent_constructor_ir(
        "module M\npublic build : (String * String * String) -> (String * String * String)\nlet build t = match t with | (a, b, c) -> (c, a, b)\n",
    );
    if cfg!(all(target_arch = "x86_64", target_os = "windows")) {
        assert_eq!(ir.matches("stack_store").count(), 3, "{ir}");
    } else {
        assert!(!ir.contains("stack_store"), "{ir}");
        assert!(ir.contains("= (i64, i64, i64, i64, i64) -> i64"), "{ir}");
    }
}

#[test]
fn concurrent_four_field_reuse_counts_the_token_as_an_argument() {
    let ir = concurrent_constructor_ir(
        "module M\npublic build : (String * String * String * String) -> (String * String * String * String)\nlet build t = match t with | (a, b, c, d) -> (d, a, b, c)\n",
    );
    if cfg!(all(target_arch = "x86_64", target_os = "windows")) {
        assert_eq!(ir.matches("stack_store").count(), 4, "{ir}");
    } else {
        assert!(!ir.contains("stack_store"), "{ir}");
        assert!(ir.contains("= (i64, i64, i64, i64, i64, i64) -> i64"), "{ir}");
    }
}

#[test]
fn concurrent_five_field_construction_keeps_the_general_entry() {
    let ir = concurrent_constructor_ir(
        "module M\npublic build : String -> Bytes -> Bool -> Char -> String -> (String * Bytes * Bool * Char * String)\nlet build a b c d e = (a, b, c, d, e)\n",
    );
    assert_eq!(ir.matches("stack_store").count(), 5, "{ir}");
}

#[test]
fn concurrent_raw_float_in_the_fourth_slot_keeps_the_descriptor() {
    let ir = concurrent_constructor_ir(
        "module M\npublic build : String -> Bytes -> Bool -> Float -> (String * Bytes * Bool * Float)\nlet build a b c d = (a, b, c, d)\n",
    );
    assert_eq!(ir.matches("stack_store").count(), 4, "{ir}");
}

#[test]
fn merging_literals_with_owned_text_keeps_the_dynamic_release() {
    assert_eq!(
        run(
            "module Main\nlet has text suffix =\n  let needle = if text = \"literal\" then \"literal\" else suffix ++ \"!\"\n  String.contains text needle\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (if has \"literal\" \"ignored\" && has \"dynamic!\" \"dynamic\" then \"ok\" else \"wrong\")\n"
        ),
        (0, "ok\n".into())
    );
}

#[test]
fn concurrent_array_push_checks_the_count_atomically_and_writes_a_spare_slot() {
    let ir = concurrent_entry(
        "module M\npublic run : String -> Array String -> Array String\nlet run s xs = Array.push s xs\n",
    );
    assert_eq!(ir.matches("atomic_load").count(), 1, "{ir}");
    assert!(ir.contains("icmp ult"), "room check:\n{ir}");
    assert_eq!(ir.matches("store.i64").count(), 2, "element and length stores:\n{ir}");
    assert_eq!(call_count(&ir), 1, "only the runtime fallback remains:\n{ir}");
    assert!(!ir.contains("symbol_value"), "no inline allocation:\n{ir}");
}

#[test]
fn concurrent_array_push_boxes_a_float_only_on_the_fallback() {
    let ir = concurrent_entry(
        "module M\npublic run : Float -> Array Float -> Array Float\nlet run n xs = Array.push n xs\n",
    );
    let (check, branches) = ir.split_once("brif").unwrap_or_else(|| panic!("{ir}"));
    assert!(check.contains("atomic_load"), "{ir}");
    assert_eq!(call_count(check), 0, "the input should stay raw:\n{ir}");
    assert_eq!(call_count(branches), 2, "box and push on the slow path:\n{ir}");
    assert!(branches.contains("symbol_value"), "the buffer records raw Float slots:\n{ir}");
}

#[test]
fn concurrent_array_set_guards_the_index_and_local_owner_before_storing() {
    let ir = concurrent_entry(
        "module M\npublic run : Int -> Float -> Array Float -> Array Float\nlet run i v xs = Array.unsafeSet i v xs\n",
    );
    assert_eq!(ir.matches("atomic_load").count(), 1, "{ir}");
    assert!(ir.contains("icmp ult") && ir.contains("brif"), "{ir}");
    assert_eq!(ir.matches("store.i64").count(), 1, "missing native overwrite:\n{ir}");
    assert!(!ir.contains("symbol_value"), "no cached allocator state:\n{ir}");
}

#[test]
fn concurrent_array_length_is_a_native_load() {
    let ir = function_ir_options(
        "M.fai",
        "module M\npublic length : Array Int -> Int\nlet length values = Array.length values\n",
        "length",
        fai_db::SourceOrigin::User,
        false,
        true,
    )
    .remove(0);
    assert_eq!(call_count(&ir), 0, "read-only length needs no runtime call:\n{ir}");
    assert!(ir.contains("load.i64"), "missing length load:\n{ir}");
}

#[test]
fn concurrent_array_float_reads_use_raw_slots() {
    let ir = function_ir_options("M.fai", "module M\npublic at : Int -> Array Float -> Float\nlet at i values = Array.unsafeGet i values\n", "at", fai_db::SourceOrigin::User, false, true).remove(0);
    assert_eq!(call_count(&ir), 1, "only the bounds fault remains:\n{ir}");
    assert!(ir.contains("load.f64"), "missing raw float load:\n{ir}");
}

#[test]
fn byte_reads_use_unsigned_native_loads_without_reference_counts() {
    let ir = entry_ir(
        "module M\npublic at : Int -> Bytes -> Int\nlet at i bytes = Bytes.unsafeGet i bytes + Bytes.unsafeGet (i + 1) bytes\n",
        "at",
    );
    assert_eq!(ir.matches("uload8.i64").count(), 2, "bytes are zero-extended:\n{ir}");
    assert_eq!(call_count(&ir), 2, "only the two terminal bounds faults remain:\n{ir}");
    assert!(!ir.contains("store "), "reads must not touch the reference count:\n{ir}");
    assert!(!ir.contains("ishl"), "native indices/results need no tagging:\n{ir}");
    assert_terminal_fault(&ir);
}

#[test]
fn concurrent_byte_reads_keep_the_native_read_path() {
    let ir = function_ir_options(
        "M.fai",
        "module M\npublic at : Int -> Bytes -> Int\nlet at i bytes = Bytes.unsafeGet i bytes\n",
        "at",
        fai_db::SourceOrigin::User,
        false,
        true,
    )
    .remove(0);
    assert!(ir.contains("uload8.i64"), "immutable reads are concurrency-safe:\n{ir}");
    assert_eq!(call_count(&ir), 1, "only the bounds fault remains:\n{ir}");
    assert!(!ir.contains("store "), "no reference-count stores:\n{ir}");
}

#[test]
fn permuted_wrapper_globals_keep_their_effect_order() {
    let src = "module M\nlet index =\n  let _ = stdConsole.writeLine \"index\"\n  0\nlet value =\n  let _ = stdConsole.writeLine \"value\"\n  \"new\"\nlet array =\n  let _ = stdConsole.writeLine \"array\"\n  [| \"old\" |]\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let xs = Array.unsafeSet index value array\n  r.console.writeLine (Array.unsafeGet 0 xs)\n";
    assert_eq!(run(src), (0, "index\nvalue\narray\nnew\n".into()));
}

#[test]
fn permuted_wrapper_preserves_full_width_values_and_shared_sources() {
    let src = "module M\nlet update value xs = Array.unsafeSet 0 value (Array.push value xs)\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let xs = [| 1, 2 |]\n  let value = 9223372036854775807\n  let ys = update value xs\n  let zs = Array.unsafeSet 0 (Array.unsafeGet 1 xs) xs\n  let good = Array.toList xs = [1, 2] && Array.toList ys = [value, 2, value] && Array.toList zs = [2, 2]\n  r.console.writeLine (if good then \"ok\" else \"wrong\")\n";
    assert_eq!(run(src), (0, "ok\n".into()));
}

#[track_caller]
fn assert_terminal_fault(ir: &str) {
    let lines: Vec<_> = ir.lines().map(str::trim).collect();
    assert!(
        lines.windows(2).any(|p| p[0].contains("call fn") && p[1].starts_with("trap ")),
        "a runtime fault must be immediately terminal:\n{ir}"
    );
}

#[test]
fn array_fault_block_is_terminal() {
    let ir = entry_ir(
        "module M\npublic at : Int -> Array Float -> Float\nlet at i xs = Array.unsafeGet i xs\n",
        "at",
    );
    assert_terminal_fault(&ir);
    assert!(!ir.contains("f64const 0.0"), "no dummy Float on an impossible return edge:\n{ir}");
}

#[test]
fn raw_division_fault_block_is_terminal() {
    assert_terminal_fault(&entry_ir(
        "module M\npublic divide : Int -> Int -> Int\nlet divide x y = x / y\n",
        "divide",
    ));
}

#[test]
fn literal_zero_fault_continues_only_in_a_dead_block() {
    assert_terminal_fault(&entry_ir(
        "module M\npublic divide : Unit -> Int\nlet divide u = 1 / 0\n",
        "divide",
    ));
}

#[test]
fn tagged_division_retains_only_its_real_fallback_return() {
    let ir = entry_ir(
        "module M\npublic divide : { value : Int | _ } -> Int -> Int\nlet divide r y = r.value / y\n",
        "divide",
    );
    assert_terminal_fault(&ir);
    assert!(call_count(&ir) >= 2, "a boxed-operand fallback may still return:\n{ir}");
}

#[test]
fn shadow_bounds_fault_is_terminal() {
    let src = "module M\npublic at : Array Float -> Float\nlet at xs = if Array.length xs > 0 then Array.unsafeGet 0 xs else 1.0\n";
    let ir =
        function_ir_options("M.fai", src, "at", fai_db::SourceOrigin::User, true, false).remove(0);
    assert_terminal_fault(&ir);
    fai_test_cases::program("bounds", src, "at", ("get", "shadow", "f64"));
}

fn main_printing(expr: &str) -> String {
    main_printing_with(expr, "Console")
}

fn main_printing_with(expr: &str, effects: &str) -> String {
    formatdoc! {r#"
        module M

        public main : Runtime -> Unit / {{ {effects} }}
        let main runtime = runtime.console.writeLine ({expr})
    "#}
}

#[test]
fn unknown_function_value_has_guarded_saturated_fast_path() {
    let ir = entry_ir(
        "module M\npublic call : (Int -> Int) -> Int -> Int\nlet call f x = f x\n",
        "call",
    );
    assert!(ir.contains("call_indirect"), "exact immortal closures call their entry:\n{ir}");
    assert!(
        ir.contains("icmp") && ir.contains("brif"),
        "closure state and arity stay guarded:\n{ir}"
    );
}

#[test]
fn fixed_shape_reuse_has_a_call_free_rebuild_block() {
    let ir = entry_ir(
        "module M\npublic rebuild : { a : Bool, b : Bool } -> { a : Bool, b : Bool }\nlet rebuild x = { a = x.a, b = not x.b }\n",
        "rebuild",
    );
    assert!(
        ir.split("block")
            .any(|block| block.matches("store").count() >= 3 && !block.contains("call ")),
        "a reused cell writes its header and two fields without a runtime call:\n{ir}"
    );
}

#[test]
fn list_emptiness_needs_no_constructor_tag_load() {
    let ir = entry_ir(
        "module M\npublic empty : List 'a -> Bool\nlet empty xs = match xs with | [] -> true | _ :: _ -> false\n",
        "empty",
    );
    assert!(
        !ir.lines().any(|line| line.contains("load") && line.contains("+24")),
        "list tags come from the immediate bit:\n{ir}"
    );
}

#[test]
fn borrowed_list_match_has_no_alias_reference_count_traffic() {
    let ir = entry_ir(
        "module M\npublic empty : List 'a -> Bool\nlet empty xs = match xs with | [] -> true | _ :: _ -> false\n",
        "empty",
    );
    assert!(
        !ir.contains("load.") && !ir.contains("store "),
        "an inspect-only match does not own an alias:\n{ir}"
    );
}

#[test]
fn list_constructor_predicates_use_the_original_word_bit() {
    let ir = entry_ir(
        "module M\npublic empty : List Int -> Bool\nlet empty xs = match xs with | [] -> true | _ :: _ -> false\n",
        "empty",
    );
    assert!(ir.contains("icmp_imm ne"), "the nil decision reads the tag bit directly:\n{ir}");
}

#[test]
fn reversed_constructor_order_uses_the_opposite_bit_predicate() {
    let ir = entry_ir(
        "module M\ntype T = | Full Int | Empty\nlet empty value = match value with | Full _ -> false | Empty -> true\n",
        "empty",
    );
    assert!(ir.contains("icmp_imm eq"), "the boxed-first decision tests a clear tag bit:\n{ir}");
}

#[test]
fn scalar_list_scan_keeps_the_callers_root_borrowed() {
    let source = "module M\npublic scan : Int -> List Int -> Int\nlet scan acc xs = match xs with | [] -> acc | x :: rest -> scan (acc + x) rest\n";
    let ir = entry_ir(source, "scan");
    assert_eq!(
        ir.lines().filter(|line| line.trim_start().starts_with("store")).count(),
        0,
        "the caller owns the root; the complete traversal borrows:\n{ir}"
    );
}

#[test]
fn non_scalar_list_elements_keep_ordinary_reference_counting() {
    let source = "module M\npublic scan : Int -> List String -> Int\nlet scan acc xs = match xs with | [] -> acc | x :: rest -> scan (acc + String.length x) rest\n";
    let ir = entry_ir(source, "scan");
    assert!(
        ir.lines().filter(|line| line.trim_start().starts_with("store")).count() > 1,
        "non-scalar elements retain the ordinary ownership path:\n{ir}"
    );
}

#[test]
fn generic_local_drops_test_the_immediate_tag_before_calling_runtime() {
    let source =
        "module M\npublic choose : Bool -> 'a -> 'a -> 'a\nlet choose c a b = if c then a else b\n";
    let ir = entry_ir(source, "choose");
    assert_eq!(
        ir.matches("band_imm").count(),
        2,
        "both discarded generic values are tag-checked:\n{ir}"
    );
}

#[test]
fn scalar_tree_search_updates_only_the_retained_root_count() {
    let source = "module M\ntype Tree = | End | Node Tree Int Int Tree\nlet find key tree = match tree with | End -> None | Node l k v r -> if key < k then find key l else if key > k then find key r else Some v\n";
    let ir = entry_ir(source, "find");
    assert_eq!(
        ir.lines().filter(|line| line.trim_start().starts_with("store")).count(),
        1,
        "only the final root release writes a count:\n{ir}"
    );
}

#[test]
fn resource_bearing_data_keeps_incremental_cursor_release() {
    let source = "module M\ntype Tree = | End | Node Reader Tree\nlet scan tree = match tree with | End -> true | Node _ rest -> scan rest\n";
    let ir = entry_ir(source, "scan");
    assert!(
        ir.lines().filter(|line| line.trim_start().starts_with("store")).count() > 1,
        "native resources retain their ordinary finalization points:\n{ir}"
    );
}

#[test]
fn escaping_tree_cursors_keep_owned_results() {
    let source = "module M\ntype Tree = | End | Node Int Tree\nlet find key tree = match tree with | End -> End | Node value rest -> if key = value then tree else find key rest\n";
    let ir = entry_ir(source, "find");
    assert!(
        ir.lines().filter(|line| line.trim_start().starts_with("store")).count() > 1,
        "an escaping cursor needs independent ownership:\n{ir}"
    );
}

#[test]
fn float_tree_search_preserves_a_niche_payload_after_root_release() {
    let source = "module M\ntype Tree = | End | Node Tree Int Float Tree\nlet find key tree = match tree with | End -> None | Node l k v r -> if key < k then find key l else if key > k then find key r else Some v\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let tree = Node End 2 (Float.fromBits 0x7ff8000000000042) End\n  let result = match find 2 tree with | None -> 0 | Some value -> Float.toBits value\n  r.console.writeLine (Int.toString result)\n";
    assert_eq!(run(source), (0, "9221120237041090626\n".into()));
}

#[test]
fn fresh_small_data_writes_its_header_and_fields_inline() {
    let ir =
        entry_ir("module M\npublic pair : Bool -> Bool * Bool\nlet pair b = (b, not b)\n", "pair");
    assert!(
        ir.split("\nblock")
            .any(|block| block.matches("store").count() >= 4 && !block.contains("stack_store")),
        "a pool hit writes the header and fields directly:\n{ir}"
    );
}

#[test]
fn missing_reuse_tokens_have_an_inline_pool_path() {
    let ir = entry_ir(
        "module M\npublic rebuild : { a : Bool, b : Bool } -> { a : Bool, b : Bool }\nlet rebuild value = { a = value.a, b = not value.b }\n",
        "rebuild",
    );
    assert!(
        ir.split("\nblock")
            .any(|block| block.matches("store").count() >= 4 && block.contains("load")),
        "a missing token can pop a pool cell and write the header/fields directly:\n{ir}"
    );
}

#[test]
fn generic_list_head_needs_no_scalar_descriptor() {
    let ir = entry_ir(
        "module M\npublic pick : 'a -> List 'a -> 'a\nlet pick fallback xs = match xs with | [] -> fallback | x :: _ -> x\n",
        "pick",
    );
    assert!(
        !ir.lines().any(|line| line.contains("load") && line.contains("+8")),
        "cons fields always have uniform layout:\n{ir}"
    );
}

#[test]
fn typed_adt_projections_use_the_proven_compact_header() {
    let source = "module M\npublic type T = | Empty | Pair Bool Bool\npublic sum : T -> Bool\nlet sum value = match value with | Empty -> false | Pair x y -> x && y\n";
    let ir = entry_ir(source, "sum");
    assert!(
        !ir.lines().any(|line| line.contains("load") && line.contains("+24")),
        "a proven compact ADT needs no extended tag load:\n{ir}"
    );
    assert!(!ir.contains("select"), "the field prefix is constant:\n{ir}");
}

#[test]
fn a_data_building_tail_loop_fetches_pool_heads_before_the_header() {
    let ir = entry_ir(
        "module M\nlet build n acc = if n <= 0 then acc else build (n - 1) (true :: acc)\n",
        "build",
    );
    let entry = ir.split("\nblock").nth(1).unwrap();
    assert!(
        entry.contains("call ") && entry.contains("jump "),
        "the loop caches its pool base at entry:\n{ir}"
    );
}

#[test]
fn generic_list_float_heads_keep_boxed_slot_semantics() {
    let source = "module M\nlet pick fallback xs = match xs with | [] -> fallback | x :: _ -> x\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Float.toString (pick 0.0 [1.25, 2.0] + pick 2.5 []))\n";
    assert_eq!(run(source), (0, "3.75\n".into()));
}

#[test]
fn a_recursive_leaf_does_not_fetch_pool_heads() {
    let ir = entry_ir(
        "module M\ntype Tree = | Leaf | Node Tree Tree\nlet build n = if n <= 0 then Leaf else Node (build (n - 1)) (build (n - 1))\n",
        "build",
    );
    let entry = ir.split("\nblock").nth(1).unwrap();
    assert!(
        !entry.contains("call "),
        "branch-only data construction fetches the pool lazily:\n{ir}"
    );
}

#[test]
fn guarded_apply_preserves_partial_over_and_captured_calls() {
    let source = "module M\nlet apply n f x = if n = 0 then f x else apply (n - 1) f x\nlet plus a b = a + b\nlet make n = fun x -> n + x\nlet twice f x = apply 1 f (apply 1 f x)\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let partial = apply 1 plus 3\n  let captured = make 5\n  let result = partial 4 + twice captured 2 + apply 1 (fun x -> x * 2) 9\n  r.console.writeLine (Int.toString result)\n";
    assert_eq!(run(source), (0, "37\n".into()));
}

#[test]
fn guarded_apply_preserves_unknown_over_application() {
    let source = "module M\nlet apply n f x y = if n = 0 then f x y else apply (n - 1) f x y\nlet make n = fun x -> n + x\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (apply 1 make 20 22))\n";
    assert_eq!(run(source), (0, "42\n".into()));
}

#[test]
fn guarded_apply_retains_boxed_float_and_generic_results() {
    let source = "module M\nlet apply n f x = if n = 0 then f x else apply (n - 1) f x\nlet twice x = x * 2.0\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let xs = apply 1 identity [1.25, 2.5]\n  r.console.writeLine (Float.toString (apply 1 twice (List.foldl (fun a b -> a + b) 0.0 xs)))\n";
    assert_eq!(run(source), (0, "7.5\n".into()));
}

#[track_caller]
fn assert_branch_uses_comparison(source: &str, name: &str, comparison: &str) {
    let ir = entry_ir(source, name);
    let line = ir.lines().find(|line| line.contains(comparison)).unwrap_or_else(|| panic!("{ir}"));
    let predicate = line.split('=').next().unwrap().trim();
    assert!(
        ir.contains(&format!("brif {predicate},")),
        "branch must use the original predicate:\n{ir}"
    );
}

#[test]
fn direct_comparison_branches_on_its_raw_predicate() {
    assert_branch_uses_comparison(
        "module M\npublic choose : Int -> Float\nlet choose x = if x < 0 then 1.0 else 2.0\n",
        "choose",
        "icmp slt",
    );
}

#[test]
fn let_aliased_comparison_retains_its_raw_predicate() {
    assert_branch_uses_comparison(
        "module M\npublic choose : Int -> Float\nlet choose x =\n  let b = x < 0\n  let alias = b\n  if alias then 1.0 else 2.0\n",
        "choose",
        "icmp slt",
    );
}

#[test]
fn tail_loop_branches_on_the_original_predicate() {
    assert_branch_uses_comparison(
        "module M\npublic sum : Int -> Int -> Int\nlet sum n acc = if n <= 0 then acc else sum (n - 1) (acc + n)\n",
        "sum",
        "icmp sle",
    );
}

#[test]
fn aggregate_return_branches_on_the_original_predicate() {
    assert_branch_uses_comparison(
        "module M\npublic choose : Int -> (Float * Float)\nlet choose x = if x < 0 then (1.0, 2.0) else (3.0, 4.0)\n",
        "choose",
        "icmp slt",
    );
}

#[test]
fn predicate_used_as_a_value_keeps_its_bool_tag() {
    let source = "module M\nlet choose x =\n  let b = x < 0\n  (b, if b then 1 else 2)\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let (yes, a) = choose (-1)\n  let (no, b) = choose 1\n  r.console.writeLine (if yes && not no && a = 1 && b = 2 then \"ok\" else \"wrong\")\n";
    assert_eq!(run(source), (0, "ok\n".into()));
}

#[test]
fn joined_and_loop_carried_bools_use_their_current_values() {
    let source = "module M\nlet choose flag x =\n  let b = if flag then x < 0 else x > 0\n  if b then 1 else 2\nlet loop n flag acc =\n  if n <= 0 then acc else loop (n - 1) (not flag) (acc + choose flag n)\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (loop 10 true 0))\n";
    assert_eq!(run(source), (0, "15\n".into()));
}

#[test]
fn decimal_conversion_passes_the_full_integer_in_a_register() {
    let ir = entry_ir(
        "module M\npublic display : Int -> String\nlet display n = Int.toString n\n",
        "display",
    );
    assert_eq!(call_count(&ir), 1, "only decimal formatting:\n{ir}");
    assert!(!ir.contains("sadd_overflow"), "unneeded integer tag guard:\n{ir}");
}

#[test]
fn integer_and_literal_append_share_one_native_call() {
    let ir = entry_ir(
        "module M\npublic display : String -> Int -> String\nlet display s n = s ++ Int.toString n ++ \"\\n\"\n",
        "display",
    );
    assert_eq!(call_count(&ir), 1, "no number box or intermediate String:\n{ir}");
}

#[test]
fn short_literal_append_has_an_inline_store_and_one_slow_call() {
    let ir = entry_ir(
        "module M\npublic append : String -> String\nlet append s = s ++ \"ab\"\n",
        "append",
    );
    assert!(
        ir.contains("iconst.i16") && ir.contains("store notrap"),
        "literal bytes are stored inline:\n{ir}"
    );
    assert_eq!(call_count(&ir), 1, "only the concat fallback calls out:\n{ir}");
}

#[test]
fn long_literal_append_keeps_the_runtime_path() {
    let ir = entry_ir(
        "module M\npublic append : String -> String\nlet append s = s ++ \"12345678901234567\"\n",
        "append",
    );
    assert!(!ir.contains("store "), "long literals do not expand stores:\n{ir}");
    assert_eq!(call_count(&ir), 1);
}

#[test]
fn empty_literal_append_needs_no_call() {
    let ir = entry_ir(
        "module M\npublic append : String -> String\nlet append s = s ++ \"\"\n",
        "append",
    );
    assert_eq!(call_count(&ir), 0);
}

#[test]
fn literal_append_evaluates_its_left_operand_once() {
    let source = "module M\nlet left =\n  let _ = stdConsole.writeLine \"left\"\n  \"prefix\"\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (left ++ \"ab\")\n";
    assert_eq!(run(source), (0, "left\nprefixab\n".into()));
}

#[test]
fn unmatched_pattern_fallthrough_emits_a_trap() {
    // Deliberately bypass check_file to exercise the backend's invariant guard.
    let ir =
        entry_ir("module M\npublic f : Bool -> Int\nlet f b = match b with | true -> 7\n", "f");
    assert!(ir.contains("trap user1"), "unmatched input must trap: {ir}");
}

#[track_caller]
fn assert_runtime_int(body: &str, expected: &str) {
    let source = formatdoc! {r#"
        module M
        public main : Runtime -> Unit / {{ Console }}
        let main runtime =
          let value = {body}
          runtime.console.writeLine (Int.toString value)
    "#};
    let (code, out) = run(&source);
    assert_eq!((code, out.trim()), (0, expected));
}

#[test]
fn runtime_int_branch_untags_the_else_result() {
    assert_runtime_int(
        "if Bytes.isEmpty (Bytes.fromString \"a\") then 0 else Bytes.unsafeGet 0 (Bytes.fromString \"a\")",
        "97",
    );
}

#[test]
fn runtime_int_branch_preserves_the_raw_else_result() {
    assert_runtime_int(
        "if Bytes.isEmpty (Bytes.fromString \"a\") then Bytes.length (Bytes.fromString \"xyz\") else 43",
        "43",
    );
}

#[test]
fn runtime_int_string_length_in_a_conditional() {
    assert_runtime_int("if false then 0 else String.length \"é😀\"", "2");
}

#[test]
fn runtime_int_char_code_in_a_conditional() {
    assert_runtime_int("if false then 0 else Char.toCode 'a'", "97");
}

#[test]
fn runtime_int_tail_loop_exit_untags_a_primitive() {
    let source = indoc! {r#"
        module M
        get : Int -> Bytes -> Int
        let get n bytes =
          if n < 0 then 0
          else if n = 0 then Bytes.length bytes
          else get (n - 1) bytes
        public main : Runtime -> Unit / { Console }
        let main runtime =
          runtime.console.writeLine (Int.toString (get 4 (Bytes.fromString "abc")))
    "#};
    assert_eq!(run(source), (0, "3\n".into()));
}

#[test]
fn runtime_int_tail_loop_exit_preserves_a_raw_alternative() {
    let source = indoc! {r#"
        module M
        get : Int -> Bytes -> Int
        let get n bytes =
          if n = 0 then Bytes.length bytes
          else if n < 0 then 43
          else get (n - 1) bytes
        public main : Runtime -> Unit / { Console }
        let main runtime =
          runtime.console.writeLine (Int.toString (get (-1) (Bytes.fromString "abc")))
    "#};
    assert_eq!(run(source), (0, "43\n".into()));
}

#[test]
fn runtime_int_first_class_call_preserves_a_raw_branch() {
    let source = indoc! {r#"
        module M
        choose : Bool -> Bytes -> Int
        let choose flag bytes = if flag then Bytes.length bytes else 43
        let apply f = f false (Bytes.fromString "abc")
        public main : Runtime -> Unit / { Console }
        let main runtime = runtime.console.writeLine (Int.toString (apply choose))
    "#};
    assert_eq!(run(source), (0, "43\n".into()));
}

#[track_caller]
fn assert_host_int_result(arguments: &str, expected: &str) {
    let source = formatdoc! {r#"
        module M
        foreign "fai_int_add" hostAdd : Int -> Int -> Int / {{ Clock }}
        public main : Runtime -> Unit / {{ Console, Clock }}
        let main runtime =
          let value = if false then 0 else hostAdd {arguments}
          runtime.console.writeLine (Int.toString value)
    "#};
    let (code, out) = run_std(&source);
    assert_eq!((code, out.trim()), (0, expected));
}

#[test]
fn runtime_int_host_result_unboxes_large_positive_values() {
    assert_host_int_result("4611686018427387904 1", "4611686018427387905");
}

#[test]
fn runtime_int_host_result_unboxes_large_negative_values() {
    assert_host_int_result("(0 - 4611686018427387904) (0 - 2)", "-4611686018427387906");
}

#[test]
fn runtime_int_merge_boxes_a_large_raw_alternative() {
    let source = indoc! {r#"
        module M
        foreign "fai_int_add" hostAdd : Int -> Int -> Int / { Clock }
        public main : Runtime -> Unit / { Console, Clock }
        let main runtime =
          let value = if false then hostAdd 1 2 else 4611686018427387905
          runtime.console.writeLine (Int.toString value)
    "#};
    assert_eq!(run_std(source), (0, "4611686018427387905\n".into()));
}

#[test]
fn const_evaluates_arguments_left_to_right() {
    let source = indoc! {r#"
        module M
        public main : Runtime -> Unit / { Console }
        let main r = const (r.console.writeLine "first") (r.console.writeLine "second")
    "#};
    assert_eq!(run(source), (0, "first\nsecond\n".into()));
}

#[test]
fn const_over_application_preserves_argument_and_body_order() {
    let source = indoc! {r#"
        module M
        mark : Console -> String -> 'a -> 'a / { Console }
        let mark console message value =
          let _ = console.writeLine message
          value
        public main : Runtime -> Unit / { Console }
        let main r =
          const
            (mark r.console "first" (fun text -> r.console.writeLine text))
            (r.console.writeLine "second")
            (mark r.console "third" "called")
    "#};
    assert_eq!(run(source), (0, "first\nsecond\nthird\ncalled\n".into()));
}

#[test]
fn const_partial_application_keeps_one_owned_result() {
    let source = indoc! {r#"
        module M
        mark : Console -> String -> String -> String / { Console }
        let mark console message value =
          let _ = console.writeLine message
          value
        public main : Runtime -> Unit / { Console }
        let main r =
          let keep = const (mark r.console "first" ("sa" ++ "ved"))
          let value = keep (r.console.writeLine "second")
          r.console.writeLine (value ++ value)
    "#};
    assert_eq!(run(source), (0, "first\nsecond\nsavedsaved\n".into()));
}

#[test]
fn nested_const_applications_preserve_order() {
    let source = indoc! {r#"
        module M
        public main : Runtime -> Unit / { Console }
        let main r =
          const
            (const (r.console.writeLine "first") (r.console.writeLine "middle"))
            (r.console.writeLine "last")
    "#};
    assert_eq!(run(source), (0, "first\nmiddle\nlast\n".into()));
}

#[test]
fn const_keeps_a_scalar_float_result() {
    let source = indoc! {r#"
        module M
        public main : Runtime -> Unit / { Console }
        let main r =
          let value = const 3.5 (r.console.writeLine "discard")
          r.console.writeLine (Float.toString (value + 1.0))
    "#};
    assert_eq!(run(source), (0, "discard\n4.5\n".into()));
}

#[test]
fn const_keeps_a_niche_option_result() {
    let source = indoc! {r#"
        module M
        public main : Runtime -> Unit / { Console }
        let main r =
          let value = const (Some 3.5) (r.console.writeLine "discard")
          match value with
          | None -> r.console.writeLine "missing"
          | Some number -> r.console.writeLine (Float.toString number)
    "#};
    assert_eq!(run(source), (0, "discard\n3.5\n".into()));
}

#[test]
fn niche_construction_keeps_uniform_lambda_payloads_intact() {
    let source = "module M\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let same = List.all (fun x -> Option.withDefault 0 (Some x) = x) [0, 1, 9223372036854775807]\n  r.console.writeLine (if same then \"ok\" else \"failed\")\n";
    assert_eq!(run_std(source), (0, "ok\n".into()));
}

#[test]
fn fusion_preserves_initializer_before_source_effects() {
    let source = indoc! {r#"
        module M
        mark : Console -> String -> 'a -> 'a / { Console }
        let mark console text value =
          let _ = console.writeLine text
          value
        public main : Runtime -> Unit / { Console }
        let main r =
          let value = Array.foldl (fun acc x -> acc + x) (mark r.console "init" 0) (mark r.console "source" [| 1, 2 |])
          r.console.writeLine (Int.toString value)
    "#};
    assert_eq!(run(source), (0, "init\nsource\n3\n".into()));
}

#[test]
fn partial_search_predicate_keeps_its_own_short_circuiting() {
    let source = indoc! {r#"
        module M
        public main : Runtime -> Unit / { Console }
        let main r =
          let found = List.any (fun n -> 1 / n = 1) [1, 0]
          r.console.writeLine (if found then "found" else "missing")
    "#};
    assert_eq!(run(source), (0, "found\n".into()));
}

#[test]
fn hello_world() {
    let src = main_printing("\"Hello, Fai!\"");
    let (code, out) = run(&src);
    assert_eq!(code, 0, "clean exit");
    assert_eq!(out, "Hello, Fai!\n");
}

#[test]
fn arithmetic() {
    let (code, out) = run(&main_printing("Int.toString (1 + 2 * 3)"));
    assert_eq!(code, 0);
    assert_eq!(out, "7\n");
}

#[test]
fn string_concat() {
    let (code, out) = run(&main_printing("\"a\" ++ \"b\" ++ \"c\""));
    assert_eq!(code, 0);
    assert_eq!(out, "abc\n");
}

#[test]
fn string_concat_chain_of_many_pieces() {
    // A longer right-associative `++` chain (with a mid-chain empty piece) is
    // left-reassociated and built in one growing buffer; the bytes come out in
    // source order.
    let (code, out) =
        run(&main_printing("\"a\" ++ \"bc\" ++ \"def\" ++ \"\" ++ \"ghij\" ++ \"k\""));
    assert_eq!(code, 0);
    assert_eq!(out, "abcdefghijk\n");
}

#[test]
fn conditional() {
    let (code, out) = run(&main_printing("if 1 < 2 then \"yes\" else \"no\""));
    assert_eq!(code, 0);
    assert_eq!(out, "yes\n");
}

#[test]
fn cross_definition_call() {
    let src = indoc! {r#"
        module M

        let double x = x + x

        public main : Runtime -> Unit / { Console }
        let main runtime = runtime.console.writeLine (Int.toString (double 21))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "42\n");
}

#[test]
fn saturated_curried_call() {
    let src = indoc! {r#"
        module M

        let add x y = x + y

        public main : Runtime -> Unit / { Console }
        let main runtime = runtime.console.writeLine (Int.toString (add 40 2))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "42\n");
}

#[test]
fn three_argument_direct_call() {
    // Several register arguments at a saturated direct call.
    let src = indoc! {r#"
        module M

        let add3 a b c = a + b + c

        public main : Runtime -> Unit / { Console }
        let main runtime = runtime.console.writeLine (Int.toString (add3 10 20 12))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "42\n");
}

#[test]
fn float_direct_call_uses_registers_and_is_leak_free() {
    // A non-row-poly float function passed/returns scalar `Float` in f64 registers.
    // `powf`'s self-call is non-tail (an operand of `*.`), so it is a genuine
    // direct call exercising the register float ABI on both the argument and the
    // result; `main` direct-calls it. A clean exit also asserts no leak.
    let src = indoc! {r#"
        module M

        powf : Float -> Int -> Float
        let powf x n = if n <= 0 then 1.0 else x * powf x (n - 1)

        public main : Runtime -> Unit / { Console }
        let main runtime = runtime.console.writeLine (Float.toString (powf 2.0 10))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0, "clean exit (no leak)");
    assert_eq!(out, "1024.0\n");
}

#[test]
fn function_used_both_directly_and_first_class() {
    // The same definition is reached two ways: a saturated direct call (register
    // ABI) and as a first-class value applied through `apply_n` (the bridging
    // wrapper). Both must agree and stay leak-free.
    let src = indoc! {r#"
        module M

        let inc x = x + 1

        let apply f x = f x

        public main : Runtime -> Unit / { Console }
        let main runtime = runtime.console.writeLine (Int.toString (inc (apply inc 40)))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0, "clean exit (no leak)");
    assert_eq!(out, "42\n");
}

#[test]
fn aliased_function_is_a_direct_call() {
    // `let g = add` aliases a top-level function; `g 40 2` is copy-propagated to a
    // direct call to `add`. Correct value and a leak-free exit.
    let src = indoc! {r#"
        module M

        let add x y = x + y

        public main : Runtime -> Unit / { Console }
        let main runtime =
          let g = add
          runtime.console.writeLine (Int.toString (g 40 2))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "42\n"));
}

#[test]
fn aliased_function_used_directly_and_as_a_value() {
    // The alias is reached both as a direct call (`g 41`) and as a first-class
    // value (`apply g 40` passes its closure); both resolve to `inc`.
    let src = indoc! {r#"
        module M

        let inc x = x + 1

        let apply f x = f x

        public main : Runtime -> Unit / { Console }
        let main runtime =
          let g = inc
          runtime.console.writeLine (Int.toString (g (apply g 40)))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "42\n"));
}

#[test]
fn over_application_of_a_closure_returning_function() {
    // `constAdd 40 2` over-applies `constAdd` (arity 1, returns a closure): the
    // saturated prefix `constAdd 40` is a direct call, and the surplus `2` is
    // applied to its result through `apply_n`.
    let src = indoc! {r#"
        module M

        let constAdd x = fun y -> x + y

        public main : Runtime -> Unit / { Console }
        let main runtime = runtime.console.writeLine (Int.toString (constAdd 40 2))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "42\n"));
}

#[test]
fn over_application_of_a_borrowing_function_is_leak_free() {
    // The RC-critical case: `chooseByLen` *borrows* its list (it forwards it to the
    // borrowing `len` and returns a top-level function, capturing nothing), so
    // over-applying it lends the list for the saturated prefix. The owner (`main`'s
    // `nums`) must drop it after the call — a clean exit asserts the borrow lending
    // at the widened over-application boundary balances (no leak, no double free).
    let src = indoc! {r#"
        module M

        let add1 x = x + 1

        let add10 x = x + 10

        let len xs =
          match xs with
          | [] -> 0
          | _ :: r -> 1 + len r

        let chooseByLen xs = if len xs > 3 then add10 else add1

        public main : Runtime -> Unit / { Console }
        let main runtime =
          let nums = [1, 2, 3, 4, 5]
          runtime.console.writeLine (Int.toString (chooseByLen nums 5))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0, "clean exit (no leak)");
    assert_eq!(out, "15\n");
}

#[test]
fn aliased_row_polymorphic_function_runs() {
    // A row-polymorphic function aliased by a `let` is *not* copy-propagated to a
    // direct call (it lowers to a partial application, kept on the `apply_n` path);
    // it must still run correctly.
    let src = indoc! {r#"
        module M

        let getX r = r.x

        public main : Runtime -> Unit / { Console }
        let main runtime =
          let g = getX
          runtime.console.writeLine (Int.toString (g { x = 5, y = 9 }))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "5\n"));
}

#[test]
fn a_nullary_global_calls_its_code_without_loading_a_closure() {
    let ir = entry_ir("module M\npublic run : Unit -> Bytes\nlet run _ = Bytes.empty\n", "run");
    assert_eq!(call_count(&ir), 1, "initializer call:\n{ir}");
    assert!(!ir.contains("symbol_value") && !ir.contains("call_indirect"), "{ir}");
}

#[test]
fn a_nullary_float_initializer_returns_bits_without_a_temporary_box() {
    let ir = concurrent_entry("module M\npublic run : Unit -> Float\nlet run _ = Float.pi\n");
    assert_eq!(call_count(&ir), 1, "only the initializer call remains:\n{ir}");
    assert!(ir.contains("bitcast.f64"), "{ir}");
    assert!(!ir.contains("symbol_value") && !ir.contains("load.i64"), "{ir}");
}

#[test]
fn partial_application_via_zero_arity_binding() {
    // `inc = add 1` is a zero-arity value (a partial application); applying it
    // exercises over-application and forcing.
    let src = indoc! {r#"
        module M

        let add x y = x + y

        let inc = add 1

        public main : Runtime -> Unit / { Console }
        let main runtime = runtime.console.writeLine (Int.toString (inc 41))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "42\n");
}

#[test]
fn higher_order_with_closure_capture() {
    let src = indoc! {r#"
        module M

        let apply f x = f x

        let adder n = fun m -> n + m

        public main : Runtime -> Unit / { Console }
        let main runtime = runtime.console.writeLine (Int.toString (apply (adder 40) 2))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "42\n");
}

/// A loop that builds a one-argument lambda each iteration and applies it through
/// a higher-order callee, so the lambda is a genuinely first-class value that does
/// not escape the loop. `cap` is the lambda body: `x + 1` captures nothing, `x + n`
/// captures the loop variable.
fn closure_loop_prog(cap: &str, n: i32) -> String {
    formatdoc! {r#"
        module M

        applyLam : (Int -> Int) -> Int -> Int
        let applyLam f v = f v

        go : Int -> Int -> Int
        let go n acc =
          if n <= 0 then acc else go (n - 1) (acc + applyLam (fun x -> {cap}) n)

        public main : Runtime -> Unit / {{ Console }}
        let main rt = rt.console.writeLine (Int.toString (go {n} 0))
    "#}
}

/// A loop that conses a fresh capturing lambda onto an accumulator list, so each
/// closure *escapes* (it is stored in the returned list); `main` then applies them.
fn escaping_closure_prog(n: i32) -> String {
    formatdoc! {r#"
        module M

        collect : Int -> List (Int -> Int) -> List (Int -> Int)
        let collect n acc =
          if n <= 0 then acc else collect (n - 1) ((fun x -> x + n) :: acc)

        sumApply : List (Int -> Int) -> Int
        let sumApply fs =
          match fs with
          | [] -> 0
          | f :: r -> f 10 + sumApply r

        public main : Runtime -> Unit / {{ Console }}
        let main rt = rt.console.writeLine (Int.toString (sumApply (collect {n} [])))
    "#}
}

#[test]
fn non_capturing_lambda_allocates_no_closure_cell() {
    // `fun x -> x + 1` captures nothing, so it compiles to a shared immortal static
    // closure: building it on every loop iteration allocates no closure cell, so
    // the closure-allocation count is independent of the iteration count.
    let prog = |n| closure_loop_prog("x + 1", n);
    let (code_a, out_a, closures_a) = run_closure_counted(&prog(50));
    let (code_b, out_b, closures_b) = run_closure_counted(&prog(100));
    assert_eq!((code_a, out_a.trim()), (0, "1325"), "clean exit, correct sum");
    assert_eq!((code_b, out_b.trim()), (0, "5150"), "clean exit, correct sum");
    assert_eq!(closures_b - closures_a, 0, "a non-capturing lambda allocates no closure cell");
}

#[test]
fn non_escaping_capturing_lambda_stack_allocates_no_heap_cell() {
    // `fun x -> x + n` captures the loop variable but does not escape (it is only
    // applied), so escape analysis stack-allocates it: no *heap* closure cell per
    // iteration. A clean (leak-free) exit proves the captures are still released
    // and the stack cell is never freed.
    let prog = |n| closure_loop_prog("x + n", n);
    let (code_a, out_a, closures_a) = run_closure_counted(&prog(50));
    let (code_b, out_b, closures_b) = run_closure_counted(&prog(100));
    assert_eq!((code_a, out_a.trim()), (0, "2550"), "clean exit, correct sum");
    assert_eq!((code_b, out_b.trim()), (0, "10100"), "clean exit, correct sum");
    assert_eq!(
        closures_b - closures_a,
        0,
        "a non-escaping capturing lambda allocates no heap closure cell",
    );
}

#[test]
fn escaping_capturing_lambda_heap_allocates_per_iteration() {
    // The contrast: a capturing lambda consed into a returned list escapes, so it
    // stays a heap cell — 50 extra iterations add exactly 50 closure allocations.
    let (code_a, out_a, closures_a) = run_closure_counted(&escaping_closure_prog(50));
    let (code_b, out_b, closures_b) = run_closure_counted(&escaping_closure_prog(100));
    assert_eq!((code_a, out_a.trim()), (0, "1775"), "clean exit, correct sum");
    assert_eq!((code_b, out_b.trim()), (0, "6050"), "clean exit, correct sum");
    assert_eq!(
        closures_b - closures_a,
        50,
        "an escaping capturing lambda heap-allocates one cell per iteration",
    );
}

#[test]
fn non_capturing_lambda_value_emits_no_make_closure_call() {
    // Use a recursive user combinator to keep the callback first-class.
    // Standard List.map can fuse and inline the lambda into its loop.
    let src = indoc! {r#"
        module M

        myMap : (Int -> Int) -> List Int -> List Int
        let myMap f xs =
          match xs with
          | [] -> []
          | x :: rest -> f x :: myMap f rest

        useIt : List Int -> List Int
        let useIt xs = myMap (fun x -> x + 1) xs
    "#};
    let ir = function_ir(src, "useIt").join("\n");
    assert!(ir.contains("symbol_value"), "references the static closure symbol:\n{ir}");
    assert!(!ir.contains("func_addr"), "no closure cell is built:\n{ir}");
    assert!(!ir.contains("(i64, i64, i64, i64) -> i64"), "no fai_make_closure call:\n{ir}");
    fai_test_cases::program("storage", src, "useIt", "static");
}

#[test]
fn a_generated_map_loop_is_called_with_its_arguments() {
    let source = "module M\npublic mapAll : List Int -> List Int\nlet mapAll xs = List.map (fun x -> x + 1) xs\n";
    let ir = entry_ir(source, "mapAll");
    assert!(!ir.contains("call_indirect") && !ir.contains("symbol_value"), "{ir}");
    assert_eq!(call_count(&ir), 1, "one direct call to the fused loop:\n{ir}");
}

#[test]
fn non_escaping_capturing_lambda_emits_stack_cell_not_make_closure() {
    // A capturing lambda passed to a higher-order function that only applies it
    // does not escape, so it is built in a stack cell: the code address is taken
    // (`func_addr`), but `fai_make_closure` (its 4-argument signature) is not
    // called. A user `myMap` is used (rather than `List.map`, which deforests and
    // would inline the lambda away) so the escape-analysis behavior is exercised.
    let src = indoc! {r#"
        module M

        myMap : (Int -> Int) -> List Int -> List Int
        let myMap f xs =
          match xs with
          | [] -> []
          | x :: r -> f x :: myMap f r

        useIt : Int -> List Int -> List Int
        let useIt k xs = myMap (fun x -> x + k) xs
    "#};
    let ir = function_ir(src, "useIt").join("\n");
    assert!(ir.contains("func_addr"), "a stack closure cell stores the code address:\n{ir}");
    assert!(
        !ir.contains("(i64, i64, i64, i64) -> i64"),
        "a stack closure does not call fai_make_closure:\n{ir}",
    );
    fai_test_cases::program("storage", src, "useIt", "stack");
}

/// A loop that maps a *partially applied* function (`add k`) over a small list, so
/// the partial application is first-class but does not escape the loop.
fn pap_map_loop_prog(n: i32) -> String {
    // `myMap` is a user higher-order function (not `List.map`, which would deforest
    // and consume the partial application differently), so the escape analysis of a
    // non-escaping partial application passed to a HOF is exercised directly.
    formatdoc! {r#"
        module M

        add : Int -> Int -> Int
        let add a b = a + b

        myMap : (Int -> Int) -> List Int -> List Int
        let myMap f xs =
          match xs with
          | [] -> []
          | x :: r -> f x :: myMap f r

        sumList : List Int -> Int
        let sumList xs =
          match xs with
          | [] -> 0
          | x :: r -> x + sumList r

        go : Int -> Int -> Int
        let go n acc =
          if n <= 0 then acc else go (n - 1) (acc + sumList (myMap (add n) [1, 2, 3]))

        public main : Runtime -> Unit / {{ Console }}
        let main rt = rt.console.writeLine (Int.toString (go {n} 0))
    "#}
}

#[test]
fn non_escaping_partial_application_stack_allocates_no_heap_cell() {
    // `add n` partially applies a known function and is passed to `List.map`, which
    // only applies it — so escape analysis stack-allocates the partial application:
    // no heap PAP cell per iteration, and a clean (leak-free) exit.
    let (code_a, out_a, paps_a) = run_pap_counted(&pap_map_loop_prog(50));
    let (code_b, out_b, paps_b) = run_pap_counted(&pap_map_loop_prog(100));
    // sum([1+n, 2+n, 3+n]) = 6 + 3n, summed over n = 1..N.
    assert_eq!((code_a, out_a.trim()), (0, "4125"), "clean exit, correct sum");
    assert_eq!((code_b, out_b.trim()), (0, "15750"), "clean exit, correct sum");
    assert_eq!(paps_b - paps_a, 0, "a non-escaping partial application allocates no heap cell");
}

#[test]
fn escaping_partial_application_heap_allocates_per_iteration() {
    // The contrast: a partial application consed into a returned list escapes, so it
    // stays a heap cell — 50 extra iterations add exactly 50 PAP allocations.
    let prog = |n: i32| {
        formatdoc! {r#"
            module M

            add : Int -> Int -> Int
            let add a b = a + b

            collect : Int -> List (Int -> Int) -> List (Int -> Int)
            let collect n acc = if n <= 0 then acc else collect (n - 1) (add n :: acc)

            sumApply : List (Int -> Int) -> Int
            let sumApply fs =
              match fs with
              | [] -> 0
              | f :: r -> f 10 + sumApply r

            public main : Runtime -> Unit / {{ Console }}
            let main rt = rt.console.writeLine (Int.toString (sumApply (collect {n} [])))
        "#}
    };
    let (code_a, _out_a, paps_a) = run_pap_counted(&prog(50));
    let (code_b, _out_b, paps_b) = run_pap_counted(&prog(100));
    assert_eq!(code_a, 0, "clean exit");
    assert_eq!(code_b, 0, "clean exit");
    assert_eq!(paps_b - paps_a, 50, "an escaping partial application heap-allocates per iteration");
}

/// The `FoldPipeline` workload: a CAF composed from `>>` and a partial
/// application (`shift k`), folded over a range. Without confinement the CAF is
/// rebuilt per element (two `>>` closures and one `shift` partial application each);
/// once `simplify` reduces the composition to arithmetic, fusion makes it a
/// register loop that allocates neither.
fn fold_pipeline_prog(n: i32) -> String {
    formatdoc! {r#"
        module M

        shift : Int -> Int -> Int
        let shift k x = x + k

        transform : Int -> Int
        let transform = (fun x -> x + 1) >> (fun x -> x * 2) >> shift 3

        run : Int -> Int
        let run n = List.foldl (fun acc x -> acc + transform x) 0 (List.range 0 n)

        public main : Runtime -> Unit / {{ Console }}
        let main rt = rt.console.writeLine (Int.toString (run {n}))
    "#}
}

#[test]
fn caf_composition_fold_allocates_no_per_element_closure_or_pap() {
    // `transform x` reduces to `((x + 1) * 2) + 3`, so neither the `>>` closures nor
    // the `shift 3` partial application are built — at *any* element count. Both the
    // closure and partial-application counts are therefore independent of `n`
    // (without confinement they would grow by 2 and 1 per element, respectively).
    // run(n) = sum over [0, n) of (2x + 5) = n^2 + 4n.
    let (code_a, out_a, _allocs_a, closures_a, paps_a) = run_all_counted(&fold_pipeline_prog(50));
    let (code_b, out_b, _allocs_b, closures_b, paps_b) = run_all_counted(&fold_pipeline_prog(100));
    assert_eq!((code_a, out_a.trim()), (0, "2700"), "clean exit, correct sum");
    assert_eq!((code_b, out_b.trim()), (0, "10400"), "clean exit, correct sum");
    assert_eq!(closures_b - closures_a, 0, "no per-element heap closure cell");
    assert_eq!(paps_b - paps_a, 0, "no per-element heap partial-application cell");
}

#[test]
fn let_bound_lambda_applied_in_scope_is_direct_called() {
    // `f` is a let-bound lambda applied twice in scope (the inliner keeps a
    // multiply-used local value), so each saturated application is a direct call to
    // the lifted function — no `fai_apply_n` dispatch (its 3-argument signature is
    // absent) — reading the captured `k` from the closure's own cell.
    let src = indoc! {r#"
        module M

        useTwice : Int -> Int
        let useTwice k =
          let f = fun x -> x + k
          f 10 + f 20
    "#};
    let ir = function_ir(src, "useTwice").join("\n");
    assert!(
        !ir.contains("(i64, i64, i64) -> i64"),
        "a saturated closure-local call is direct, not via fai_apply_n:\n{ir}",
    );
}

#[test]
fn let_bound_lambda_direct_call_is_correct_and_leak_free() {
    // The same shape, run end to end: a clean (leak-free) exit proves the direct
    // call consumes the closure exactly as `apply_n` would (its captures released,
    // the stack cell never freed), and the arithmetic is correct.
    let src = indoc! {r#"
        module M

        useTwice : Int -> Int
        let useTwice k =
          let f = fun x -> x + k
          f 10 + f 20

        public main : Runtime -> Unit / { Console }
        let main rt = rt.console.writeLine (Int.toString (useTwice 5))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "40\n"), "(10 + 5) + (20 + 5)");
}

#[test]
fn escaping_capturing_lambda_emits_make_closure_call() {
    // The contrast: a capturing lambda consed into a returned list escapes, so it
    // is built on the heap via `fai_make_closure` (its 4-argument signature).
    let src = indoc! {r#"
        module M

        collect : Int -> List (Int -> Int) -> List (Int -> Int)
        let collect n acc =
          if n <= 0 then acc else collect (n - 1) ((fun x -> x + n) :: acc)
    "#};
    let ir = function_ir(src, "collect").join("\n");
    assert!(
        ir.contains("(i64, i64, i64, i64) -> i64"),
        "an escaping capturing lambda calls fai_make_closure:\n{ir}",
    );
    fai_test_cases::program("storage", src, "collect", "heap");
}

#[test]
fn equality_on_strings() {
    let (code, out) = run(&main_printing("if \"a\" = \"a\" then \"eq\" else \"ne\""));
    assert_eq!(code, 0);
    assert_eq!(out, "eq\n");
}

#[test]
fn boxed_overflow_integer_round_trips() {
    // 2^62 overflows the immediate range and must box, print, and free cleanly.
    let (code, out) = run(&main_printing("Int.toString (4611686018427387904 + 0)"));
    assert_eq!(code, 0);
    assert_eq!(out, "4611686018427387904\n");
}

#[test]
fn short_circuit_and_or() {
    let (code, out) = run(&main_printing("if (1 < 2) && (3 < 4) then \"both\" else \"no\""));
    assert_eq!(code, 0);
    assert_eq!(out, "both\n");
    let (code, out) = run(&main_printing("if (5 < 2) || (3 < 4) then \"some\" else \"no\""));
    assert_eq!(code, 0);
    assert_eq!(out, "some\n");
}

#[test]
fn short_circuit_chain_branches_on_comparisons_without_tagged_retests() {
    let source =
        "module M\npublic choose : Int -> Bool\nlet choose x = x = 1 || x = 2 || x = 3 || x = 4\n";
    let ir = entry_ir(source, "choose");
    assert!(!ir.contains("icmp_imm ne"), "intermediate Bool results are retested:\n{ir}");
}

#[test]
fn short_circuit_conjunction_preserves_order_and_skips_effects() {
    let source = r#"module M
say : Runtime -> String -> Bool -> Bool / { Console }
let say r message value =
  let _ = r.console.writeLine message
  value
public main : Runtime -> Unit / { Console }
let main r =
  let result = (say r "first" true && say r "second" false) && say r "skipped" true
  r.console.writeLine (if result then "yes" else "no")
"#;
    assert_eq!(run(source), (0, "first\nsecond\nno\n".into()));
}

#[test]
fn short_circuit_disjunction_preserves_order_and_skips_effects() {
    let source = r#"module M
say : Runtime -> String -> Bool -> Bool / { Console }
let say r message value =
  let _ = r.console.writeLine message
  value
public main : Runtime -> Unit / { Console }
let main r =
  let result = (say r "first" false || say r "second" true) || say r "skipped" false
  r.console.writeLine (if result then "yes" else "no")
"#;
    assert_eq!(run(source), (0, "first\nsecond\nyes\n".into()));
}

#[test]
fn short_circuit_mixed_decisions_evaluate_each_selected_operand_once() {
    let source = r#"module M
say : Runtime -> String -> Bool -> Bool / { Console }
let say r message value =
  let _ = r.console.writeLine message
  value
public main : Runtime -> Unit / { Console }
let main r =
  let result = ((say r "a" true && say r "b" false) || (say r "c" false || say r "d" true)) && not (say r "e" false)
  r.console.writeLine (if result then "yes" else "no")
"#;
    assert_eq!(run(source), (0, "a\nb\nc\nd\ne\nyes\n".into()));
}

#[test]
fn short_circuit_values_do_not_move_past_strict_bindings() {
    let source = r#"module M
say : Runtime -> String -> Bool -> Bool / { Console }
let say r message value =
  let _ = r.console.writeLine message
  value
public main : Runtime -> Unit / { Console }
let main r =
  let result = say r "saved" true || say r "skipped" false
  let _ = r.console.writeLine "between"
  r.console.writeLine (if result then "yes" else "no")
"#;
    assert_eq!(run(source), (0, "saved\nbetween\nyes\n".into()));
}

#[test]
fn short_circuit_shared_values_remain_single_evaluation() {
    let source = r#"module M
say : Runtime -> String -> Bool -> Bool / { Console }
let say r message value =
  let _ = r.console.writeLine message
  value
public main : Runtime -> Unit / { Console }
let main r =
  let result = say r "once" false || say r "twice" true
  let stored = [result, not result, result]
  r.console.writeLine (if stored = [true, false, true] then "yes" else "no")
"#;
    assert_eq!(run(source), (0, "once\ntwice\nyes\n".into()));
}

#[test]
fn shared_boolean_merge_keeps_uniform_boundaries() {
    let source = r#"module M
public classify : Int -> (Bool * Bool * Int)
let classify x =
  let selected = if x < 0 then x = (0 - 3) else x < 3
  (selected, not selected, if selected then 10 else 20)
public main : Runtime -> Unit / { Console }
let main r =
  let results = List.map classify [(0 - 3), (0 - 1), 0, 2, 3]
  let expected = [(true, false, 10), (false, true, 20), (true, false, 10), (true, false, 10), (false, true, 20)]
  r.console.writeLine (if results = expected then "ok" else "bad")
"#;
    assert_eq!(run(source), (0, "ok\n".into()));
}

#[test]
fn boolean_merge_rebinds_loop_carried_values() {
    let source = r#"module M
let collect n previous out =
  if n = 0 then out
  else
    let selected = if n % 2 = 0 then previous else not previous
    collect (n - 1) selected (selected :: out)
public main : Runtime -> Unit / { Console }
let main r =
  r.console.writeLine (if collect 5 false [] = [true, false, false, true, true] then "ok" else "bad")
"#;
    assert_eq!(run(source), (0, "ok\n".into()));
}

#[test]
fn short_circuit_skips_division_and_bounds_traps() {
    let source = r#"module M
public decide : Int -> Bool
let decide x = (x = 0 || 10 / x > 1) || Bytes.unsafeGet x Bytes.empty = 0
public main : Runtime -> Unit / { Console }
let main r =
  let x = Option.withDefault 1 (Int.fromString "0")
  r.console.writeLine (if decide x then "yes" else "no")
"#;
    assert_eq!(run(source), (0, "yes\n".into()));
}

#[test]
fn short_circuit_releases_owned_operands_on_early_exits() {
    let source = r#"module M
let inspect text = String.length text > 0 || String.contains "x" text || String.length text = 0
public main : Runtime -> Unit / { Console }
let main r =
  let text = String.join "" ["dynamic", " text"]
  let result = inspect text && (text = "dynamic text" || String.length text = 0)
  r.console.writeLine (if result then "yes" else "no")
"#;
    assert_eq!(run(source), (0, "yes\n".into()));
}

#[test]
fn short_circuit_decisions_preserve_float_total_order() {
    let source = r#"module M
let outside x = not (x >= 0.0 && x <= 1.0) || x = -0.0
public main : Runtime -> Unit / { Console }
let main r =
  let values = [-0.0, 0.0, 0.5, Float.fromBits 0x7ff8000000000001, Float.fromBits 0x7ff0000000000000]
  let results = List.map outside values
  r.console.writeLine (if results = [true, false, false, true, true] then "yes" else "no")
"#;
    assert_eq!(run(source), (0, "yes\n".into()));
}

#[test]
fn short_circuit_nested_callback_preserves_selected_calls() {
    let source = r#"module M
let count cmp n acc =
  if n = 0 then acc else
    let selected = n > 1 && cmp 7 9 <= 0
    count cmp (n - 1) (if selected then acc + 1 else acc)
public main : Runtime -> Unit / { Console }
let main r =
  let cmp a b =
    let _ = r.console.writeLine "compare"
    a - b
  r.console.writeLine (Int.toString (count cmp 3 0))
"#;
    assert_eq!(run(source), (0, "compare\ncompare\n2\n".into()));
}

#[test]
fn unary_negation() {
    let (code, out) = run(&main_printing("Int.toString (0 - (-5))"));
    assert_eq!(code, 0);
    assert_eq!(out, "5\n");
}

#[test]
fn nested_conditionals() {
    let src = indoc! {r#"
        module M

        let sign n = if n < 0 then "neg" else if n = 0 then "zero" else "pos"

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (sign (0 - 3))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "neg\n");
}

#[test]
fn let_block_in_body() {
    let src = indoc! {r#"
        module M

        let compute n =
          let doubled = n + n
          let plus1 = doubled + 1
          plus1 * 2

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (compute 10))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "42\n");
}

#[test]
fn inequality_on_strings() {
    let (code, out) = run(&main_printing("if \"a\" <> \"b\" then \"diff\" else \"same\""));
    assert_eq!(code, 0);
    assert_eq!(out, "diff\n");
}

// ── M4: data types, pattern matching, lists, Float ────────────────────────────

#[test]
fn adt_constructor_and_match() {
    let src = indoc! {r#"
        module M

        public type Shape =
          | Circle Int
          | Rect Int Int

        public area : Shape -> Int
        let area s =
          match s with
          | Circle r -> 3 * r * r
          | Rect w h -> w * h

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (area (Rect 3 4)))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0, "clean exit");
    assert_eq!(out, "12\n");
}

#[test]
fn nullary_constructor_match() {
    let src = indoc! {r#"
        module M

        public describe : Option Int -> String
        let describe opt =
          match opt with
          | None -> "none"
          | Some n -> Int.toString n

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (describe None)
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "none\n");
}

#[test]
fn list_map_and_fold() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let xs = [1, 2, 3, 4]
          let ys = List.map (fun x -> x * x) xs
          r.console.writeLine (Int.toString (List.foldl (fun acc x -> acc + x) 0 ys))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "30\n");
}

#[test]
fn cons_and_recursive_length() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (List.length (1 :: 2 :: 3 :: [])))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "3\n");
}

#[test]
fn list_pattern_match() {
    let src = indoc! {r#"
        module M

        public firstOr : Int -> List Int -> Int
        let firstOr d xs =
          match xs with
          | [] -> d
          | x :: _ -> x

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (firstOr 0 [7, 8, 9]))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "7\n");
}

#[test]
fn option_combinators_from_prelude() {
    let (code, out) = run(&main_printing(
        "Int.toString (Option.withDefault 0 (Option.map (fun x -> x + 1) (Some 41)))",
    ));
    assert_eq!(code, 0);
    assert_eq!(out, "42\n");
}

#[test]
fn float_arithmetic_and_to_string() {
    let (code, out) = run(&main_printing("Float.toString (1.5 + 2.5)"));
    assert_eq!(code, 0);
    assert_eq!(out, "4.0\n");
}

/// Unboxed monomorphic floats: a tail-recursive float-accumulator loop allocates
/// a constant number of heap cells regardless of its iteration count. A
/// regression that re-boxed per-operation floats would make the count scale with
/// the iterations and fail this gate.
#[test]
fn unboxed_float_loop_allocates_independently_of_iterations() {
    let program = |n: i64| {
        formatdoc! {r#"
            module M

            sumFrom : Float -> Int -> Int -> Float
            let sumFrom acc i n =
              if i >= n then acc else sumFrom (acc + Int.toFloat i) (i + 1) n

            public main : Runtime -> Unit / {{ Console }}
            let main runtime = runtime.console.writeLine (Float.toString (sumFrom 0.0 0 {n}))
        "#}
    };
    let (code, _out, few) = run_counted(&program(10));
    assert_eq!(code, 0, "clean exit");
    let (_, _, many) = run_counted(&program(100_000));
    assert_eq!(
        few, many,
        "an unboxed float loop must allocate a constant number of cells (got {few} vs {many})"
    );
}

#[test]
fn float_conversions_and_sqrt() {
    let (code, out) = run(&main_printing("Float.toString (Float.sqrt (Int.toFloat 16))"));
    assert_eq!(code, 0);
    assert_eq!(out, "4.0\n");
}

#[test]
fn structural_equality_on_data() {
    let (code, out) = run(&main_printing("if [1, 2, 3] = [1, 2, 3] then \"eq\" else \"ne\""));
    assert_eq!(code, 0);
    assert_eq!(out, "eq\n");
}

#[test]
fn char_equality() {
    let (code, out) = run(&main_printing("if 'a' = 'a' then \"eq\" else \"ne\""));
    assert_eq!(code, 0);
    assert_eq!(out, "eq\n");
}

#[test]
fn char_ordering() {
    let (code, out) = run(&main_printing("if 'a' < 'b' then \"lt\" else \"ge\""));
    assert_eq!(code, 0);
    assert_eq!(out, "lt\n");
}

#[test]
fn char_pattern_match() {
    let src = indoc! {r#"
        module M

        let classify c =
          match c with
          | 'a' -> "first"
          | 'z' -> "last"
          | _ -> "other"

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (classify 'z')
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "last\n");
}

#[test]
fn char_unicode_escape_literal() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (if '\u{1F600}' = '\u{1F600}' then "eq" else "ne")
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "eq\n");
}

#[test]
fn char_to_string_ascii() {
    let (code, out) = run(&main_printing("Char.toString 'A'"));
    assert_eq!(code, 0);
    assert_eq!(out, "A\n");
}

#[test]
fn char_to_string_multibyte() {
    let (code, out) = run(&main_printing("Char.toString '\\u{1F600}'"));
    assert_eq!(code, 0);
    assert_eq!(out, "\u{1F600}\n");
}

#[test]
fn char_to_code_renders_int() {
    let (code, out) = run(&main_printing("Int.toString (Char.toCode 'A')"));
    assert_eq!(code, 0);
    assert_eq!(out, "65\n");
}

#[test]
fn char_from_code_valid_round_trips() {
    let (code, out) =
        run(&main_printing("Char.toString (Option.withDefault 'z' (Char.fromCode 66))"));
    assert_eq!(code, 0);
    assert_eq!(out, "B\n");
}

#[test]
fn char_from_code_surrogate_is_none() {
    // 0xD800 is a surrogate, so `fromCode` is `None` and the default is used.
    let (code, out) =
        run(&main_printing("Char.toString (Option.withDefault 'z' (Char.fromCode 55296))"));
    assert_eq!(code, 0);
    assert_eq!(out, "z\n");
}

#[test]
fn chars_sort_by_code_point() {
    let expr = "String.join \"\" (List.map Char.toString (List.sort ['c', 'a', 'b']))";
    let (code, out) = run(&main_printing(expr));
    assert_eq!(code, 0);
    assert_eq!(out, "abc\n");
}

#[test]
fn char_as_dict_key() {
    // A Char key exercises the BST's structural comparison at runtime.
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let d = Dict.insert 'b' "two" (Dict.insert 'a' "one" Dict.empty)
          r.console.writeLine (Option.withDefault "?" (Dict.get 'b' d))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "two\n");
}

#[test]
fn char_tuple_destructuring_runs() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let (a, b) = ('x', 'y')
          r.console.writeLine (Char.toString a ++ Char.toString b)
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "xy\n");
}

#[test]
fn multi_arm_char_match_with_escape_runs() {
    let src = indoc! {r#"
        module M

        let name c =
          match c with
          | 'a' -> "alpha"
          | '\n' -> "newline"
          | ' ' -> "space"
          | _ -> "other"

        public main : Runtime -> Unit / { Console }
        let main r =
          r.console.writeLine (name '\n' ++ "," ++ name ' ' ++ "," ++ name 'a' ++ "," ++ name 'q')
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "newline,space,alpha,other\n");
}

#[test]
fn tuple_construction_and_destructuring() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let pair = (40, 2)
          let (a, b) = pair
          r.console.writeLine (Int.toString (a + b))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "42\n");
}

#[test]
fn dict_runs() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let d = Dict.insert 1 10 (Dict.insert 3 30 (Dict.insert 2 20 Dict.empty))
          r.console.writeLine (Int.toString (Option.withDefault 0 (Dict.get 2 d) + Dict.size d))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "23\n");
}

#[test]
fn string_ops_run() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (String.join "-" (List.map String.toUpper (String.split " " "hi there world")))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "HI-THERE-WORLD\n");
}

#[test]
fn sort_runs() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let xs = List.sort [3, 1, 2]
          r.console.writeLine (Int.toString (List.foldl (fun acc x -> acc * 10 + x) 0 xs))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "123\n");
}

#[test]
fn record_literal_and_field_access() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let p = { x = 1, y = 2 }
          r.console.writeLine (Int.toString (p.x + p.y))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0, "clean exit");
    assert_eq!(out, "3\n");
}

#[test]
fn record_update_runs() {
    let src = indoc! {r#"
        module M

        public type P = { a : Int, b : Int }

        public shift : P -> P
        let shift p = { p with a = p.a + 10 }

        public main : Runtime -> Unit / { Console }
        let main r =
          let q = shift { a = 1, b = 2 }
          r.console.writeLine (Int.toString (q.a + q.b))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "13\n");
}

#[test]
fn record_pattern_and_punning() {
    let src = indoc! {r#"
        module M

        public type Point = { x : Int, y : Int }

        public describe : Point -> Int
        let describe pt =
          match pt with
          | { x = 0, y } -> y
          | { x, y } -> x + y

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (describe { x = 0, y = 5 }))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "5\n");
}

#[test]
fn record_destructuring_let() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let p = { a = 40, b = 2 }
          let { a, b } = p
          r.console.writeLine (Int.toString (a + b))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "42\n");
}

#[test]
fn nested_match_and_or_patterns() {
    let src = indoc! {r#"
        module M

        public classify : Int -> String
        let classify n =
          match n with
          | 0 | 1 -> "small"
          | _ -> "big"

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (classify 1)
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "small\n");
}

#[test]
fn float_comparison_runs() {
    let (code, out) = run(&main_printing("if 2.0 < 3.0 then \"lt\" else \"ge\""));
    assert_eq!(code, 0);
    assert_eq!(out, "lt\n");
}

#[test]
fn float_sort_orders_ascending() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let xs = List.sort [3.0, 1.0, 2.0]
          r.console.writeLine (String.join " " (List.map Float.toString xs))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "1.0 2.0 3.0\n");
}

#[test]
fn float_list_fold_returns_correct_value() {
    // A self-tail-recursive fold with a `Float` accumulator reading `Float`
    // elements of a list compiles to a loop whose result is an unboxed `f64`.
    // Regression: the loop's exit representation was taken from the loop node's
    // static type, which a desugared `match` records as `Error`, so the `f64`
    // result was mistaken for a boxed word and unboxed (a wild dereference).
    let src = indoc! {r#"
        module M

        sumF : Float -> List Float -> Float
        let sumF acc xs =
          match xs with
          | [] -> acc
          | x :: rest -> sumF (acc + x) rest

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Float.toString (sumF 0.0 [1.0, 2.0, 3.0]))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "6.0\n");
}

#[test]
fn mapped_float_list_fold_returns_correct_value() {
    // The same float-accumulator loop over a list produced by `List.map` of a
    // `Float`-returning function (the original symptom: building and folding a
    // `List Float`).
    let src = indoc! {r#"
        module M

        sumF : Float -> List Float -> Float
        let sumF acc xs =
          match xs with
          | [] -> acc
          | x :: rest -> sumF (acc + x) rest

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Float.toString (sumF 0.0 (List.map Int.toFloat (List.range 1 4))))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "6.0\n");
}
#[test]
fn three_way_compare_runs() {
    let (code, out) = run(&main_printing(
        "Int.toString (compare 3 2) ++ Int.toString (compare 2 2) ++ Int.toString (compare 1 5)",
    ));
    assert_eq!(code, 0);
    assert_eq!(out, "10-1\n");
}

#[test]
fn structural_ordering_sorts_constructors_by_declaration_order() {
    // Declaration order is the ordering: Low < Mid < High.
    let src = indoc! {r#"
        module M

        public type Rank =
          | Low
          | Mid
          | High

        public name : Rank -> String
        let name x =
          match x with
          | Low -> "L"
          | Mid -> "M"
          | High -> "H"

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (String.join "" (List.map name (List.sort [High, Low, Mid, Low])))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "LLMH\n");
}

#[test]
fn structural_equality_on_records() {
    let (code, out) =
        run(&main_printing("if { x = 1, y = 2 } = { x = 1, y = 2 } then \"eq\" else \"ne\""));
    assert_eq!(code, 0);
    assert_eq!(out, "eq\n");
    let (code, out) =
        run(&main_printing("if { x = 1, y = 2 } = { x = 1, y = 9 } then \"eq\" else \"ne\""));
    assert_eq!(code, 0);
    assert_eq!(out, "ne\n");
}

// --- Inline immediate fast path for polymorphic / maybe-immediate compare -----
// Structural `=`/`compare` on a type-variable (or nullary-bearing union/`List`/
// empty-record) operand compiles to an inline immediate guard over the structural
// runtime fallback, so the common immediate case (e.g. `Int` keys in a generic
// collection) is an inline word compare instead of an out-of-line call. The shape
// tests read the entry IR; the behavioral tests pin correctness and (via a clean,
// leak-free exit) reference-count balance across the owned/borrowed matrix.

#[test]
fn polymorphic_equality_emits_the_immediate_guard() {
    // `a = b` on a type variable is a bare `Prim::Eq`. The immediate guard ANDs
    // the two operand words (`band`) to test both-immediate before branching to the
    // inline fast arm; the old unconditional call had no such operand AND. The
    // `fai_equal` fallback is still present for the boxed case.
    let src = indoc! {r#"
        module M

        eqv : 'a -> 'a -> Bool
        let eqv a b = a = b
    "#};
    let ir = entry_ir(src, "eqv");
    // The guard: AND the operand words, branch on both-immediate, with the
    // structural call in the slow block. (Runtime symbols render as numeric refs,
    // so the call is matched by `call`, not by name.)
    assert!(ir.contains("band"), "the immediate guard ANDs the operand tags:\n{ir}");
    assert!(ir.contains("brif"), "the guard branches:\n{ir}");
    assert!(ir.contains("call"), "the structural fallback call is still present:\n{ir}");
}

#[test]
fn polymorphic_compare_emits_the_immediate_guard() {
    // `compare a b` inlines (the `Prelude.compare` prim-wrapper) to a bare
    // `Prim::Compare`; on a type variable that takes the same immediate guard over
    // the structural fallback as `=` does — proving Item 1 and the `compare`
    // wrapper compose to one inline compare.
    let src = indoc! {r#"
        module M

        cmp : 'a -> 'a -> Int
        let cmp a b = compare a b
    "#};
    let ir = entry_ir(src, "cmp");
    assert!(ir.contains("band"), "the immediate guard ANDs the operand tags:\n{ir}");
    assert!(ir.contains("brif"), "the guard branches:\n{ir}");
    assert!(ir.contains("call"), "the structural fallback call is still present:\n{ir}");
}

#[test]
fn empty_literal_equality_only_loads_the_length() {
    let ir = entry_ir("module M\npublic run : String -> Bool\nlet run s = s = \"\"\n", "run");
    assert_eq!(call_count(&ir), 0, "{ir}");
    assert_eq!(ir.matches("load.i64").count(), 1, "{ir}");
}

#[test]
fn a_three_byte_literal_compares_two_overlapping_words() {
    let ir = entry_ir("module M\npublic run : String -> Bool\nlet run s = \"λx\" = s\n", "run");
    assert_eq!(call_count(&ir), 0, "{ir}");
    assert_eq!(ir.matches("load.i16").count(), 2, "{ir}");
}

#[test]
fn scheduled_sixteen_byte_literal_equality_uses_no_calls() {
    let ir = concurrent_entry(
        "module M\npublic run : String -> Bool\nlet run s = s <> \"0123456789abcdef\"\n",
    );
    assert_eq!(call_count(&ir), 0, "{ir}");
    assert!(!ir.contains("store "), "no reference count changes:\n{ir}");
}

#[test]
fn seventeen_byte_literal_equality_keeps_the_runtime_call() {
    let ir = entry_ir(
        "module M\npublic run : String -> Bool\nlet run s = s = \"0123456789abcdefg\"\n",
        "run",
    );
    assert_eq!(call_count(&ir), 1, "{ir}");
}

#[test]
fn equality_on_an_always_boxed_type_keeps_the_direct_call() {
    // `String` is always boxed, so the immediate guard would always miss: keep the
    // direct (borrowed) structural call with no guard branch.
    let src = indoc! {r#"
        module M

        seq : String -> String -> Bool
        let seq a b = a = b
    "#};
    let ir = entry_ir(src, "seq");
    // No operand-AND guard (the only branches here are the inlined parameter
    // drops); the structural call is made directly.
    assert!(!has_immediate_bit_test(&ir), "no immediate guard for an always-boxed operand:\n{ir}");
    assert!(ir.contains("call"), "the structural call is used directly:\n{ir}");
}

#[test]
fn generic_equality_runs_on_immediate_and_boxed_instantiations() {
    let src = indoc! {r#"
        module M

        eqv : 'a -> 'a -> Bool
        let eqv a b = a = b

        public main : Runtime -> Unit / { Console }
        let main r =
          let ints = eqv 5 5 && not (eqv 5 6)
          let strs = eqv "abc" "abc" && not (eqv "abc" "abd")
          r.console.writeLine (if ints && strs then "ok" else "bad")
    "#};
    // The `Int` calls take the inline fast path; the `String` calls take the borrowed
    // fallback, with their owners released by the caller. A clean exit proves both are
    // reference-count balanced.
    let (code, out) = run(src);
    assert_eq!(code, 0, "leak-free");
    assert_eq!(out, "ok\n");
}

#[test]
fn generic_three_way_compare_on_int() {
    let src = indoc! {r#"
        module M

        cmp3 : 'a -> 'a -> String
        let cmp3 a b = if a < b then "lt" else if a > b then "gt" else "eq"

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (String.join "" [cmp3 1 2, cmp3 2 2, cmp3 3 2])
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "lteqgt\n");
}

#[test]
fn borrowed_array_scan_reads_full_width_int_slots() {
    let source = "module M\nlet sum i acc xs = if i >= Array.length xs then acc else sum (i + 1) (acc + Array.unsafeGet i xs) xs\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (sum 0 0 [| 9223372036854775807, (-9223372036854775808), 7 |]))\n";
    assert_eq!(run(source), (0, "6\n".into()));
}

#[test]
fn invariant_capturing_callback_keeps_its_environment() {
    let source = "module M\nlet loop f n x = if n <= 0 then x else loop f (n - 1) (f x)\nlet runLoop shift = loop (fun x -> x + shift) 3 1\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (runLoop 4))\n";
    assert_eq!(run(source), (0, "13\n".into()));
}

#[test]
fn invariant_partial_callback_keeps_its_stored_argument() {
    let source = "module M\nlet loop f n x = if n <= 0 then x else loop f (n - 1) (f x)\nlet shift amount value = amount + value\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (loop (shift 3) 4 1))\n";
    assert_eq!(run(source), (0, "13\n".into()));
}

#[test]
fn invariant_overapplication_keeps_the_runtime_path() {
    let source = "module M\nlet curried left = fun right -> left + right\nlet loop f n x = if n <= 0 then x else loop f (n - 1) (f x 2)\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (loop curried 3 1))\n";
    assert_eq!(run(source), (0, "7\n".into()));
}

#[test]
fn invariant_callback_keeps_effect_order() {
    let source = "module M\nlet loop f n x = if n <= 0 then x else loop f (n - 1) (f x)\nlet step x =\n  let _ = stdConsole.writeLine (Int.toString x)\n  x + 1\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (loop step 3 0))\n";
    assert_eq!(run(source), (0, "0\n1\n2\n3\n".into()));
}

#[test]
fn invariant_float_callback_keeps_the_uniform_boundary() {
    let source = "module M\nlet loop f n x = if n <= 0 then x else loop f (n - 1) (f x)\nlet step x = x + 0.25\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Float.toString (loop step 3 0.5))\n";
    assert_eq!(run(source), (0, "1.25\n".into()));
}

#[test]
fn uniform_int_leaf_combines_its_boundary_guard() {
    let source =
        "module M\npublic make : Unit -> (Int -> Int -> Int)\nlet make u = fun a b -> a - b\n";
    let functions = function_ir(source, "make");
    let leaf = &functions[1];
    assert!(
        !leaf.contains("sshr_imm"),
        "tagged subtraction needs no per-argument untagging:\n{leaf}"
    );
    assert!(leaf.contains("ssub_overflow"), "the immediate boundary is checked:\n{leaf}");
    assert_eq!(call_count(leaf), 1, "only the full-width arithmetic fallback remains:\n{leaf}");
}

#[test]
fn discarded_generic_fields_keep_the_retained_array_alive() {
    let source = "module M\ntype Slot 'a 'b = | Full 'a 'b\nlet probe i xs = match Array.unsafeGet i xs with | Full k v -> (k, xs)\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let original = [| Full 9223372036854775807 \"retained\" |]\n  let (key, kept) = probe 0 original\n  let Full other value = Array.unsafeGet 0 kept\n  r.console.writeLine (Int.toString key ++ \" \" ++ value ++ \" \" ++ Int.toString other)\n";
    assert_eq!(run(source), (0, "9223372036854775807 retained 9223372036854775807\n".into()));
}

#[test]
fn discarded_generic_tuple_field_accepts_a_raw_float_slot() {
    let source = "module M\nlet probe pair = match pair with | (first, ignored) -> (first, pair)\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let (key, kept) = probe (\"value\", 1.25)\n  let (_, number) = kept\n  r.console.writeLine (key ++ \" \" ++ Float.toString number)\n";
    assert_eq!(run(source), (0, "value 1.25\n".into()));
}

#[test]
fn unique_immediate_and_boxed_tags_need_no_header_read() {
    let source = "module M\ntype T = | Empty | Full Int\nlet kind value = match value with | Empty -> false | Full _ -> true\n";
    let ir = function_ir(source, "kind");
    assert!(!ir[0].contains("load"), "{}", ir[0]);
}

#[test]
fn reversed_unique_tags_need_no_header_read() {
    let source = "module M\ntype T = | Full Int | Empty\nlet kind value = match value with | Full _ -> false | Empty -> true\n";
    let ir = function_ir(source, "kind");
    assert!(!ir[0].contains("load"), "{}", ir[0]);
}

#[test]
fn multiple_boxed_tags_keep_dynamic_header_reads() {
    let source = "module M\ntype T = | Empty | First Int | Second Bool\nlet kind value = match value with | Empty -> 0 | First _ -> 1 | Second _ -> 2\n";
    let ir = function_ir(source, "kind");
    assert!(ir[0].contains("load"), "{}", ir[0]);
}

#[test]
fn boxed_constructor_dispatch_loads_one_tag_without_an_immediate_guard() {
    let source = "module M\ntype T = | A Int | B Int | C Int | D Int\nlet kind value = match value with | A _ -> 3 | B _ -> 5 | C _ -> 7 | D _ -> 11\n";
    let ir = entry_ir(source, "kind");
    assert_eq!(ir.matches("atomic_load").count(), 1, "{ir}");
    let entry = ir.split("\nblock1:").next().unwrap();
    assert!(!has_immediate_bit_test(entry), "{ir}");
}

#[test]
fn boxed_constructor_tags_follow_loop_rebindings() {
    let source = "module M\ntype T = | A Int | B Int | C Int\nlet loop n value = if n <= 0 then (match value with | A x -> x | B x -> x + 10 | C x -> x + 100) else match value with | A x -> loop (n - 1) (B (x + 1)) | B x -> loop (n - 1) (C (x + 1)) | C x -> loop (n - 1) (A (x + 1))\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (loop 5 (A 0)))\n";
    assert_eq!(run(source), (0, "105\n".into()));
}

#[test]
fn one_tag_observation_preserves_nested_pattern_fallthrough() {
    let source = "module M\ntype T = | A Int | B Int\nlet pick value = match value with | A 1 -> 10 | A x -> x | B x -> x + 100\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (pick (A 2) + pick (B 3)))\n";
    assert_eq!(run(source), (0, "105\n".into()));
}

#[test]
fn unique_boxed_tag_preserves_multiple_immediate_tags() {
    let source = "module M\ntype T = | First | Full Int | Last\nlet kind value = match value with | First -> 3 | Full _ -> 5 | Last -> 7\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (List.sum (List.map kind [First, Full 99, Last])))\n";
    assert_eq!(run(source), (0, "15\n".into()));
}

#[test]
fn constructor_branch_facts_do_not_leak_past_a_merge() {
    let source = "module M\ntype T = | Empty | Full Int\nlet score flag cell =\n  let first = if flag then (match cell with | Empty -> 10 | Full n -> n) else 20\n  let second = match cell with | Empty -> 1 | Full n -> n + 2\n  first + second\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (score true Empty + score false (Full 7) + score false Empty))\n";
    assert_eq!(run(source), (0, "61\n".into()));
}

#[test]
fn constructor_branch_facts_are_specific_to_the_scrutinee() {
    let source = "module M\ntype T = | Empty | Full Int\nlet score left right = match left with | Empty -> (match right with | Empty -> 1 | Full n -> n) | Full n -> (match right with | Empty -> n + 1 | Full m -> n + m)\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (score Empty (Full 4) + score (Full 4) Empty + score (Full 4) (Full 7)))\n";
    assert_eq!(run(source), (0, "20\n".into()));
}

#[test]
fn unique_tags_preserve_reversed_order_with_generic_payloads() {
    let source = "module M\ntype T 'a = | Full 'a | Empty\nlet kind value = match value with | Full _ -> 11 | Empty -> 17\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (List.sum (List.map kind [Full 1.5, Empty])))\n";
    assert_eq!(run(source), (0, "28\n".into()));
}

#[test]
fn unique_tags_do_not_depend_on_compact_headers() {
    let source = "module M\ntype T = | Empty | Wide Float Float Float Float Float Float Float Float Float\nlet kind value = match value with | Empty -> 4 | Wide _ _ _ _ _ _ _ _ _ -> 9\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (kind (Wide 1.0 2.0 3.0 4.0 5.0 6.0 7.0 8.0 9.0) + kind Empty))\n";
    assert_eq!(run(source), (0, "13\n".into()));
}

#[test]
fn projected_niche_option_string_preserves_its_parent() {
    let source = "module M\ntype Holder = | Holder (Option String)\nlet probe holder =\n  let Holder value = holder\n  let size = match value with | None -> 0 | Some text -> String.length text\n  (size, holder)\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let (first, kept) = probe (Holder (Some \"retained\"))\n  let (second, again) = probe kept\n  let (third, _) = probe again\n  r.console.writeLine (Int.toString (first + second + third))\n";
    assert_eq!(run(source), (0, "24\n".into()));
}

#[test]
fn projected_niche_option_int_preserves_its_parent() {
    let source = "module M\ntype Holder = | Holder (Option Int)\nlet probe holder =\n  let Holder value = holder\n  let number = match value with | None -> 0 | Some number -> number\n  (number, holder)\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let (first, kept) = probe (Holder (Some 9223372036854775807))\n  let (second, again) = probe kept\n  let (third, _) = probe again\n  r.console.writeLine (Int.toString (first + second + third))\n";
    assert_eq!(run(source), (0, "9223372036854775805\n".into()));
}

#[test]
fn spread_self_tail_state_uses_a_loop_without_a_self_call() {
    let source = "module M\ntype State = { value : Float }\nlet loop n state = if n <= 0 then state else loop (n - 1) { value = state.value + 1.0 }\n";
    let ir = function_ir(source, "loop");
    assert_eq!(call_count(&ir[0]), 0, "{}", ir[0]);
}

#[test]
fn spread_self_loop_rebinds_all_components_simultaneously() {
    let source = "module M\ntype State = { value : Float }\nlet loop n left right = if n <= 0 then left else loop (n - 1) right left\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (Float.toInt (loop 10001 { value = 1.0 } { value = 2.0 }).value))\n";
    assert_eq!(run(source), (0, "2\n".into()));
}

#[test]
fn spread_self_loop_preserves_untouched_float_bits() {
    let source = "module M\ntype State = { value : Float }\nlet loop n state = if n <= 0 then state else loop (n - 1) state\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let bits = -2251799813685203\n  let first = loop 0 { value = Float.fromBits bits }\n  let last = loop 10001 first\n  r.console.writeLine (if Float.toBits last.value = bits then \"yes\" else \"no\")\n";
    assert_eq!(run(source), (0, "yes\n".into()));
}

#[test]
fn spread_self_loop_keeps_non_tail_calls_and_their_results() {
    let source = "module M\ntype State = { value : Float }\nlet loop n state =\n  if n <= 0 then state else if n % 2 = 0 then\n    let prior = loop (n - 1) state\n    { value = prior.value + 2.0 }\n  else loop (n - 1) { value = state.value + 1.0 }\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (Float.toInt (loop 6 { value = 0.0 }).value))\n";
    assert_eq!(run(source), (0, "9\n".into()));
}

#[test]
fn spread_self_loop_preserves_argument_effect_order() {
    let source = "module M\ntype State = { value : Float }\nlet tick n =\n  let _ = stdConsole.writeLine (Int.toString n)\n  n\nlet loop n state = if n <= 0 then state else loop (tick (n - 1)) { value = state.value + 1.0 }\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (Float.toInt (loop 3 { value = 0.0 }).value))\n";
    assert_eq!(run(source), (0, "2\n1\n0\n3\n".into()));
}

#[test]
fn spread_self_loop_transfers_fresh_array_arguments() {
    let source = "module M\ntype State = { value : Float }\nlet loop n xs state = if n <= 0 then { value = state.value + Array.unsafeGet 0 xs } else loop (n - 1) (Array.singleton 1.0) { value = state.value + 1.0 }\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (Float.toInt (loop 1000 (Array.singleton 0.0) { value = 0.0 }).value))\n";
    assert_eq!(run(source), (0, "1001\n".into()));
}

#[test]
fn spread_result_keeps_post_call_effects() {
    let source = "module M\ntype State = { value : Float }\nlet loop n state =\n  if n <= 0 then state else\n    let prior = loop (n - 1) { value = state.value + 1.0 }\n    let _ = stdConsole.writeLine (Int.toString n)\n    prior\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (Float.toInt (loop 3 { value = 0.0 }).value))\n";
    assert_eq!(run(source), (0, "1\n2\n3\n3\n".into()));
}

#[test]
fn canonical_subtraction_callback_keeps_full_width_loop_results() {
    let source = "module M\nlet loop f n a b = if n <= 0 then a else loop f (n - 1) (f a b) b\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (loop (fun a b -> a - b) 3 (-9223372036854775808) 1))\n";
    assert_eq!(run(source), (0, "9223372036854775805\n".into()));
}

#[test]
fn reversed_subtraction_is_not_the_canonical_callback() {
    let source = "module M\nlet loop f n a = if n <= 0 then a else loop f (n - 1) (f a 1)\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (loop (fun a b -> b - a) 3 10))\n";
    assert_eq!(run(source), (0, "-9\n".into()));
}

#[test]
fn subtraction_with_a_capture_keeps_its_environment() {
    let source = "module M\nlet loop f n a = if n <= 0 then a else loop f (n - 1) (f a 1)\nlet runWith offset = loop (fun a b -> a - b + offset) 3 10\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (runWith 2))\n";
    assert_eq!(run(source), (0, "13\n".into()));
}

#[test]
fn effectful_subtraction_keeps_every_effect() {
    let source = "module M\nlet loop f n a = if n <= 0 then a else loop f (n - 1) (f a 1)\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let step a b =\n    let _ = r.console.writeLine (Int.toString a)\n    a - b\n  let value = loop step 3 10\n  r.console.writeLine (Int.toString value)\n";
    assert_eq!(run(source), (0, "10\n9\n8\n7\n".into()));
}

#[test]
fn numeric_array_loop_preserves_a_shared_input() {
    let source = "module M\nlet loop i xs = if i >= Array.length xs then xs else loop (i + 1) (Array.unsafeSet i (Array.unsafeGet i xs + 1) xs)\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let original = [| 9223372036854775807, 2, 3 |]\n  let changed = loop 0 original\n  let ok = Array.toList original = [9223372036854775807, 2, 3] && Array.toList changed = [-9223372036854775808, 3, 4]\n  r.console.writeLine (if ok then \"yes\" else \"no\")\n";
    assert_eq!(run(source), (0, "yes\n".into()));
}

#[test]
fn numeric_array_loop_preserves_float_slots() {
    let source = "module M\nlet loop i xs = if i >= Array.length xs then xs else loop (i + 1) (Array.unsafeSet i (Array.unsafeGet i xs + 0.25) xs)\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let changed = loop 0 [| 0.0, 1.0 |]\n  r.console.writeLine (if Array.toList changed = [0.25, 1.25] then \"yes\" else \"no\")\n";
    assert_eq!(run(source), (0, "yes\n".into()));
}

#[test]
fn empty_numeric_array_loop_keeps_its_input_value() {
    let source = "module M\nlet loop i xs = if i >= Array.length xs then xs else loop (i + 1) (Array.unsafeSet i (i + 1) xs)\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (if Array.toList (loop 0 [||]) = [] then \"yes\" else \"no\")\n";
    assert_eq!(run(source), (0, "yes\n".into()));
}

#[test]
fn literal_doubling_evaluates_its_operand_once() {
    let source = "module M\nvalue : Runtime -> Float / { Console }\nlet value r =\n  let _ = r.console.writeLine \"once\"\n  1.25\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Float.toString (2.0 * value r))\n";
    assert_eq!(run(source), (0, "once\n2.5\n".into()));
}

#[test]
fn positive_float_literal_order_needs_no_sign_normalization() {
    let ir = function_ir("module M\nlet below x = x < 4.0\n", "below");
    assert!(!ir[0].contains("bxor") && !ir[0].contains("ushr"), "{}", ir[0]);
}

#[test]
fn scalar_fixed_state_does_not_skip_effects() {
    let source = "module M\nlet loop i n x = if i >= n then x else\n  let _ = stdConsole.writeLine \"step\"\n  loop (i + 1) n (x * 0.5)\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (Float.toInt (loop 0 3 0.0)))\n";
    assert_eq!(run(source), (0, "step\nstep\nstep\n0\n".into()));
}

#[test]
fn scalar_specialization_keeps_unused_argument_effects() {
    let source = "module M\nlet choose level n = if level = 0 then 7 else choose (level - 1) n\nlet argument _ =\n  let _ = stdConsole.writeLine \"argument\"\n  123\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (choose 0 (argument ())))\n";
    assert_eq!(run(source), (0, "argument\n7\n".into()));
}

#[test]
fn noncanonical_comparator_predicates_preserve_effectful_calls() {
    let source = "module M\nlet count cmp n acc = if n <= 0 then acc else count cmp (n - 1) (if cmp 7 9 <= 0 then acc + 1 else acc)\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let cmp a b =\n    let _ = r.console.writeLine \"compare\"\n    a - b\n  r.console.writeLine (Int.toString (count cmp 3 0))\n";
    assert_eq!(run(source), (0, "compare\ncompare\ncompare\n3\n".into()));
}

#[test]
fn power_two_divisibility_tests_the_original_dividend_bits() {
    let ir = entry_ir(
        "module M\npublic divides : Int -> Bool\nlet divides value = value % 8 = 0\n",
        "divides",
    );
    assert!(
        ir.lines().any(|line| line.contains("band_imm") && line.trim_end().ends_with(", 7")),
        "{ir}"
    );
}

#[test]
fn small_total_integer_branches_emit_a_select() {
    let ir = entry_ir(
        "module M\npublic step : Int -> Int\nlet step value = if value % 2 = 0 then value / 2 else 3 * value + 1\n",
        "step",
    );
    assert!(ir.contains("select "), "{ir}");
    assert!(!ir.contains("brif "), "total integer alternatives should not branch:\n{ir}");
    let comparison =
        ir.lines().find(|line| line.contains("icmp_imm eq")).expect("divisibility predicate");
    let predicate = comparison.split('=').next().unwrap().trim();
    assert!(
        ir.contains(&format!("select {predicate},")),
        "select must use the raw predicate:\n{ir}"
    );
}

#[test]
fn scalar_loop_alternatives_select_the_next_state() {
    let ir = entry_ir(
        "module M\nlet count i stop values total = if i >= stop then total else if Array.unsafeGet i values then count (i + 1) stop values total else count (i + 1) stop values (total + 1)\n",
        "count",
    );
    assert!(ir.contains("select "), "small loop-state alternatives should select:\n{ir}");
}

#[test]
fn scalar_loop_selection_preserves_simultaneous_full_width_state() {
    let source = "module M\nlet loop n a b = if n <= 0 then a - b else if n % 2 = 0 then loop (n - 1) b (a + 1) else loop (n - 1) (b - 1) a\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (loop 4 9223372036854775807 (-9223372036854775808)))\n";
    assert_eq!(run(source), (0, "-1\n".into()));
}

#[test]
fn scalar_loop_selection_does_not_evaluate_a_conditional_trap() {
    let source = "module M\nlet loop n total = if n <= 0 then total else if n % 2 = 0 then loop (n - 1) (total + 1) else loop (n - 1) (total + 100 / (n - 2))\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (loop 2 0))\n";
    assert_eq!(run(source), (0, "-99\n".into()));
}

#[test]
fn scalar_loop_selection_preserves_branch_effects() {
    let source = "module M\nlet loop n total =\n  if n <= 0 then total\n  else if n % 2 = 0 then\n    let _ = stdConsole.writeLine \"even\"\n    loop (n - 1) (total + 1)\n  else\n    let _ = stdConsole.writeLine \"odd\"\n    loop (n - 1) (total - 1)\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (loop 2 0))\n";
    assert_eq!(run(source), (0, "even\nodd\n0\n".into()));
}

#[test]
fn positive_loop_division_uses_no_signed_rounding_bias() {
    let ir = entry_ir(
        "module M\npublic halve : Int -> Int -> Int\nlet halve value count = if value <= 0 then count else halve (value / 2) (count + 1)\n",
        "halve",
    );
    assert!(ir.contains("ushr_imm"), "{ir}");
    assert!(!ir.contains("sshr_imm"), "a proven positive dividend needs no sign bias:\n{ir}");
}

#[test]
fn an_unknown_signed_dividend_retains_its_rounding_bias() {
    let ir = entry_ir("module M\npublic half : Int -> Int\nlet half value = value / 2\n", "half");
    assert!(ir.contains("sshr_imm"), "negative odd values must still truncate toward zero:\n{ir}");
}

#[test]
fn small_odd_integer_multiples_use_scaled_add_ir() {
    let ir =
        entry_ir("module M\npublic triple : Int -> Int\nlet triple value = 3 * value\n", "triple");
    assert!(ir.contains("ishl_imm") && ir.contains("iadd"), "{ir}");
    assert!(!ir.contains("imul"), "a raw triple should expose scaled addition:\n{ir}");
}

#[test]
fn other_integer_multipliers_keep_the_native_multiply() {
    let ir = entry_ir(
        "module M\npublic product : Int -> Int -> Int\nlet product a b = a * b\n",
        "product",
    );
    assert!(ir.contains("imul"), "{ir}");
}

#[test]
fn generic_equality_on_an_enum_takes_the_immediate_path() {
    // Every constructor is nullary, so every value is an immediate: the guard's
    // fast arm always runs.
    let src = indoc! {r#"
        module M

        type Color =
          | Red
          | Green
          | Blue

        eqv : 'a -> 'a -> Bool
        let eqv a b = a = b

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (if eqv Red Red && not (eqv Red Blue) then "ok" else "bad")
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "ok\n");
}

#[test]
fn generic_equality_on_lists_mixes_immediate_and_boxed() {
    // `[]` is immediate (fast arm); a cons cell is boxed (borrowed fallback). A clean
    // exit confirms the owners of boxed operands are released exactly once.
    let src = indoc! {r#"
        module M

        eqv : 'a -> 'a -> Bool
        let eqv a b = a = b

        public main : Runtime -> Unit / { Console }
        let main r =
          let conses = eqv [1, 2, 3] [1, 2, 3] && not (eqv [1, 2] [1, 3])
          let mixed = not (eqv [1] [])
          r.console.writeLine (if conses && mixed then "ok" else "bad")
    "#};
    // `[1]` vs `[]` mixes a boxed and an immediate operand (the guard goes slow,
    // and `fai_equal` handles the mismatch); a clean exit confirms each boxed
    // operand is consumed exactly once.
    let (code, out) = run(src);
    assert_eq!(code, 0, "leak-free");
    assert_eq!(out, "ok\n");
}

#[test]
fn monomorphic_list_compare_is_borrow_balanced() {
    // The borrowed fallback path end-to-end: non-empty lists never hit the fast
    // arm, so every comparison borrows; a clean exit proves the caller's drops and
    // the runtime's non-consumption agree.
    let src = indoc! {r#"
        module M

        leq : List Int -> List Int -> Bool
        let leq xs ys = xs <= ys

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (if leq [1, 2] [1, 3] && not (leq [2] [1]) then "ok" else "bad")
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0, "leak-free");
    assert_eq!(out, "ok\n");
}

// --- Inline field-wise comparison of fixed-shape tuple/record operands --------
// A monomorphic tuple/record of immediate/`Int` fields compares field-wise inline
// (short-circuiting in layout order) instead of one structural `fai_compare`/
// `fai_equal` over the boxed aggregate. The shape tests read the entry IR; the
// behavioral tests pin correctness (incl. ties, field order, large boxed `Int`)
// and reference-count balance via a clean exit.

#[test]
fn tuple_compare_inlines_field_loads_not_one_structural_call() {
    // `compare a b` on `(Int * Int)` lowers to inline field loads + per-field
    // immediate guards, not a single structural call over the boxed tuple. The
    // old path was one unconditional `fai_compare` with no operand-AND guard.
    let src = indoc! {r#"
        module M

        cmp : (Int * Int) -> (Int * Int) -> Int
        let cmp a b = compare a b
    "#};
    let ir = entry_ir(src, "cmp");
    // Two field-0 loads + two field-1 loads (each operand, each field): at least
    // four loads from the tuple cells.
    let loads = ir.matches("load.i64").count();
    assert!(loads >= 4, "field words are loaded from both cells:\n{ir}");
    assert!(ir.contains("band"), "each `Int` field guards on the immediate fast path:\n{ir}");
    assert!(ir.contains("brif"), "field comparisons short-circuit:\n{ir}");
}

#[test]
fn tuple_equality_is_correct_and_leak_free() {
    let src = indoc! {r#"
        module M

        eqp : (Int * Int) -> (Int * Int) -> Bool
        let eqp a b = a = b

        public main : Runtime -> Unit / { Console }
        let main r =
          let same = eqp (1, 2) (1, 2)
          let firstDiffers = eqp (1, 2) (9, 2)
          let secondDiffers = eqp (1, 2) (1, 9)
          r.console.writeLine (if same && not firstDiffers && not secondDiffers then "ok" else "bad")
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0, "leak-free");
    assert_eq!(out, "ok\n");
}

#[test]
fn tuple_ordering_is_lexicographic() {
    let src = indoc! {r#"
        module M

        lt : (Int * Int) -> (Int * Int) -> Bool
        let lt a b = a < b

        public main : Runtime -> Unit / { Console }
        let main r =
          let firstDecides = lt (1, 9) (2, 0)
          let secondTiebreak = lt (2, 1) (2, 5)
          let equalNotLt = not (lt (2, 2) (2, 2))
          let greaterNotLt = not (lt (3, 0) (2, 9))
          r.console.writeLine
            (if firstDecides && secondTiebreak && equalNotLt && greaterNotLt then "ok" else "bad")
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "ok\n");
}

#[test]
fn tuple_with_large_boxed_int_field_compares_correctly() {
    // A field that overflows the immediate boxes; the per-field immediate guard
    // misses and falls back to the borrowed structural compare on the field word.
    // A clean exit also proves the boxed field is neither leaked nor double-freed.
    let src = indoc! {r#"
        module M

        eqp : (Int * Int) -> (Int * Int) -> Bool
        let eqp a b = a = b

        big : Int
        let big = 5000000000 * 5000000000

        public main : Runtime -> Unit / { Console }
        let main r =
          let same = eqp (big, 1) (big, 1)
          let differ = eqp (big, 1) (big, 2)
          r.console.writeLine (if same && not differ then "ok" else "bad")
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0, "leak-free");
    assert_eq!(out, "ok\n");
}

#[test]
fn record_equality_compares_fields_in_label_order() {
    // Record fields are stored sorted by label; the inline comparison must follow
    // that layout order, not source order.
    let src = indoc! {r#"
        module M

        type P = { x : Int, y : Int }

        eqp : P -> P -> Bool
        let eqp a b = a = b

        public main : Runtime -> Unit / { Console }
        let main r =
          let same = eqp { x = 1, y = 2 } { x = 1, y = 2 }
          let differ = eqp { x = 1, y = 2 } { x = 1, y = 3 }
          r.console.writeLine (if same && not differ then "ok" else "bad")
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0, "leak-free");
    assert_eq!(out, "ok\n");
}

#[test]
fn three_field_tuple_orders_lexicographically() {
    let src = indoc! {r#"
        module M

        cmp : (Int * Int * Int) -> (Int * Int * Int) -> Int
        let cmp a b = compare a b

        public main : Runtime -> Unit / { Console }
        let main r =
          let lt = cmp (1, 2, 3) (1, 2, 4)
          let gt = cmp (1, 3, 0) (1, 2, 9)
          let eq = cmp (1, 2, 3) (1, 2, 3)
          r.console.writeLine (String.join "," [Int.toString lt, Int.toString gt, Int.toString eq])
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "-1,1,0\n");
}

#[test]
fn tuple_with_bool_field_compares_correctly() {
    // A mixed immediate/`Int` shape: the `Bool` field is a bare word compare.
    let src = indoc! {r#"
        module M

        type Flagged = { flag : Bool, n : Int }

        cmp : Flagged -> Flagged -> Int
        let cmp a b = compare a b

        public main : Runtime -> Unit / { Console }
        let main r =
          let byFlag = cmp { flag = false, n = 9 } { flag = true, n = 0 }
          let byN = cmp { flag = true, n = 1 } { flag = true, n = 2 }
          r.console.writeLine (String.join "," [Int.toString byFlag, Int.toString byN])
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    // `false` (tag 0) sorts before `true` (tag 1), so the first compare is -1.
    assert_eq!(out, "-1,-1\n");
}

#[test]
fn tuple_with_string_field_uses_borrowed_structural_fallback() {
    // A boxed (`String`) field is compared through the borrowing structural call;
    // a clean exit proves the borrowed string operands are not double-freed.
    let src = indoc! {r#"
        module M

        eqp : (Int * String) -> (Int * String) -> Bool
        let eqp a b = a = b

        public main : Runtime -> Unit / { Console }
        let main r =
          let same = eqp (1, "hi") (1, "hi")
          let differ = eqp (1, "hi") (1, "no")
          r.console.writeLine (if same && not differ then "ok" else "bad")
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0, "leak-free");
    assert_eq!(out, "ok\n");
}

#[test]
fn float_bearing_tuple_keeps_the_runtime_call() {
    // A direct `Float` field is a raw-bits slot, so the shape is not inline-eligible
    // and keeps the descriptor-driven structural call. Correctness is what matters
    // here (the representation is sound via the runtime).
    let src = indoc! {r#"
        module M

        eqp : (Float * Int) -> (Float * Int) -> Bool
        let eqp a b = a = b

        public main : Runtime -> Unit / { Console }
        let main r =
          let same = eqp (1.5, 2) (1.5, 2)
          let differ = eqp (1.5, 2) (1.5, 3)
          r.console.writeLine (if same && not differ then "ok" else "bad")
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0, "leak-free");
    assert_eq!(out, "ok\n");
}

#[test]
fn recursive_tree_fold() {
    let src = indoc! {r#"
        module M

        public type Tree =
          | Leaf
          | Node Tree Int Tree

        public sumTree : Tree -> Int
        let sumTree t =
          match t with
          | Leaf -> 0
          | Node l x rt -> sumTree l + x + sumTree rt

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (sumTree (Node (Node Leaf 1 Leaf) 2 (Node Leaf 3 Leaf))))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "6\n");
}

#[test]
fn result_pattern_match() {
    let src = indoc! {r#"
        module M

        public describe : Result Int String -> String
        let describe res =
          match res with
          | Ok n -> Int.toString n
          | Err e -> e

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (describe (Ok 5) ++ describe (Err "boom"))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "5boom\n");
}

#[test]
fn set_dedups_elements() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let s = Set.insert 3 (Set.insert 1 (Set.insert 3 Set.empty))
          r.console.writeLine (Int.toString (Set.size s))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "2\n");
}

#[test]
fn nested_record_field_access() {
    let src = indoc! {r#"
        module M

        type Vec = { x : Int, y : Int }

        type Seg = { dest : Vec, src : Vec }

        public main : Runtime -> Unit / { Console }
        let main r =
          let s = { src = { x = 1, y = 2 }, dest = { x = 3, y = 4 } }
          r.console.writeLine (Int.toString (s.src.x + s.dest.y))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "5\n");
}

#[test]
fn nested_constructor_patterns() {
    let src = indoc! {r#"
        module M

        public unwrap : Option (Option Int) -> Int
        let unwrap oo =
          match oo with
          | Some (Some n) -> n
          | Some None -> 0
          | None -> 0

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (unwrap (Some (Some 7))))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "7\n");
}

#[test]
fn string_trim_and_lowercase() {
    let (code, out) = run(&main_printing("String.toLower (String.trim \"  Hello WORLD  \")"));
    assert_eq!(code, 0);
    assert_eq!(out, "hello world\n");
}

#[test]
fn random_capability_in_range() {
    // `nextInt 1` is deterministically `0` (the range `[0, 1)`).
    let (code, out) =
        run(&main_printing_with("Int.toString (runtime.random.nextInt 1)", "Console, Random"));
    assert_eq!(code, 0);
    assert_eq!(out, "0\n");
}

#[test]
fn clock_capability_reads_positive_time() {
    let (code, out) = run(&main_printing_with(
        "if runtime.clock.now () > 0 then \"ok\" else \"no\"",
        "Clock, Console",
    ));
    assert_eq!(code, 0);
    assert_eq!(out, "ok\n");
}

#[test]
fn shared_partial_application_is_applied_safely() {
    // A partial application bound to a parameter is dup'd at its use; applying it
    // must respect the refcount (it must not free storage another reference
    // holds).
    let src = indoc! {r#"
        module M

        let add a b = a + b

        let applyIt g = g 10

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (applyIt (add 5)))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "15\n");
}

#[test]
fn row_polymorphic_field_access_runs() {
    // A least-authority signature: `pick` accepts any record with an `a` field.
    let src = indoc! {r#"
        module M

        pick : { a : Int | 'r } -> Int
        let pick rec = rec.a

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (pick { a = 7, b = 9 }))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "7\n");
}

#[test]
fn row_polymorphic_offset_differs_per_call_site() {
    // `c` sits at slot 2 in `{a,b,c}` but slot 1 in `{a,c,z}`: the same function
    // reads it via runtime evidence, not a baked-in slot.
    let src = indoc! {r#"
        module M

        sumAC : { a : Int, c : Int | 'r } -> Int
        let sumAC rec = rec.a + rec.c

        public main : Runtime -> Unit / { Console }
        let main r =
          r.console.writeLine (Int.toString (sumAC { a = 1, b = 2, c = 3 } + sumAC { a = 10, c = 20, z = 9 }))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "34\n"); // (1+3) + (10+20)
}

#[test]
fn row_polymorphic_evidence_threads_through_calls() {
    // `greet` forwards its record to `emit`; the offset evidence threads through.
    let src = indoc! {r#"
        module M

        emit : { console : Console | 'r } -> String -> Unit / { Console }
        let emit env msg = env.console.writeLine msg

        greet : { console : Console | 'r } -> Unit / { Console }
        let greet env = emit env "hi"

        public main : Runtime -> Unit / { Console }
        let main r = greet r
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "hi\n");
}

#[test]
fn row_polymorphic_function_passed_first_class() {
    // `getA` (row-polymorphic) is passed as a value; its evidence is baked in.
    let src = indoc! {r#"
        module M

        getA : { a : Int | 'r } -> Int
        let getA rec = rec.a

        applyRec : ({ a : Int, b : Int } -> Int) -> Int
        let applyRec f = f { a = 5, b = 7 }

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (applyRec getA))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "5\n");
}

#[test]
fn row_polymorphic_record_update_runs() {
    let src = indoc! {r#"
        module M

        bump : { score : Int | 'r } -> { score : Int | 'r }
        let bump rec = { rec with score = rec.score + 100 }

        public main : Runtime -> Unit / { Console }
        let main r =
          let bumped = bump { name = "x", score = 5 }
          r.console.writeLine (Int.toString bumped.score)
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "105\n");
}

#[test]
fn row_polymorphic_access_of_last_sorting_field() {
    // `z` sorts after `a`/`b`, so its slot is the maximum — a non-zero evidence.
    let src = indoc! {r#"
        module M

        get : { z : Int | 'r } -> Int
        let get rec = rec.z

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (get { a = 1, b = 2, z = 99 }))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "99\n");
}

#[test]
fn row_polymorphic_outer_with_monomorphic_inner_record() {
    // `rec.p` is a row-polymorphic projection (evidence); the inner `{ x, y }` is
    // closed, so `.x`/`.y` are constant offsets.
    let src = indoc! {r#"
        module M

        getInner : { p : { x : Int, y : Int } | 'r } -> Int
        let getInner rec = rec.p.x + rec.p.y

        public main : Runtime -> Unit / { Console }
        let main r =
          r.console.writeLine (Int.toString (getInner { tag = 0, p = { x = 3, y = 4 } }))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "7\n");
}

#[test]
fn interface_value_in_a_record_field_dispatches() {
    let src = indoc! {r#"
        module M

        interface Greeter =
          greet : String -> String

        public main : Runtime -> Unit / { Console }
        let main r =
          let g = { Greeter with greet n = n ++ "!" }
          let rec = { count = 1, greeter = g }
          r.console.writeLine (rec.greeter.greet "hi")
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "hi!\n");
}

#[test]
fn row_polymorphic_update_preserves_the_other_fields() {
    let src = indoc! {r#"
        module M

        bump : { n : Int | 'r } -> { n : Int | 'r }
        let bump rec = { rec with n = rec.n + 1 }

        public main : Runtime -> Unit / { Console }
        let main r =
          let rec = { a = 1, b = 2, c = 3, n = 10, z = 99 }
          let rec2 = bump rec
          r.console.writeLine (Int.toString (rec2.a + rec2.b + rec2.c + rec2.n + rec2.z))
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "116\n"); // 1 + 2 + 3 + 11 + 99
}

#[test]
fn file_system_write_then_read_runs() {
    let path = std::env::temp_dir().join("fai-codegen-fs-roundtrip.txt");
    let path = path.to_str().unwrap().replace('\\', "/");
    let src = formatdoc! {r#"
        module M

        public main : Runtime -> Unit / {{ Console, FileSystem }}
        let main r =
          let path = Result.withDefault Path.empty (Path.fromString "{path}")
          match r.fs.writeFile path "round-trip" with
          | Err e -> r.console.writeLine (FileSystem.errorToString e)
          | Ok u ->
            match r.fs.readFile path with
            | Err e -> r.console.writeLine (FileSystem.errorToString e)
            | Ok c -> r.console.writeLine c
    "#};
    let (code, out) = run(&src);
    assert_eq!(code, 0);
    assert_eq!(out, "round-trip\n");
}

#[test]
fn env_get_unset_variable_runs() {
    // A variable that is certainly unset yields `None`, exercising the `Env`
    // capability's `Option`-wrapping deterministically.
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console, Env }
        let main r =
          match r.env.get "FAI_DEFINITELY_UNSET_PROBE_XYZ" with
          | Some v -> r.console.writeLine v
          | None -> r.console.writeLine "unset"
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "unset\n");
}

#[test]
fn runtime_threaded_through_signatured_helper() {
    // A helper that receives the full `Runtime` can project a capability, given a
    // signature (the receiver's type must be known for method access).
    let src = indoc! {r#"
        module M

        emit : Runtime -> String -> Unit / { Console }
        let emit runtime msg = runtime.console.writeLine msg

        public main : Runtime -> Unit / { Console }
        let main runtime = emit runtime "hi"
    "#};
    let (code, out) = run(src);
    assert_eq!(code, 0);
    assert_eq!(out, "hi\n");
}

// --- Reuse (in-place recycling of a unique list) ---------------------------

/// Shared `build`/`inc`/`sum` definitions plus a `use : List Int -> Int`
/// consumer, for measuring the allocations a `map`-like rebuild performs over a
/// unique vs a shared list. `use_body` references its parameter `xs`.
fn reuse_program(use_body: &str) -> String {
    formatdoc! {r#"
        module M

        let build n = if n <= 0 then [] else n :: build (n - 1)

        let inc xs =
          match xs with
          | [] -> []
          | x :: rest -> (x + 1) :: inc rest

        let sum xs =
          match xs with
          | [] -> 0
          | x :: rest -> x + sum rest

        let use xs = {use_body}

        public main : Runtime -> Unit / {{ Console }}
        let main rt = rt.console.writeLine (Int.toString (use (build 50)))
    "#}
}

#[test]
fn record_update_is_in_place_for_a_unique_record() {
    // `bumpN` rebuilds the (closed-typed, so allocation-free to thread) record `k`
    // times; each `{ rec with … }` owns its record uniquely, so it overwrites the
    // field in place — the allocation count is independent of `k`.
    let prog = |k: i32| {
        formatdoc! {r#"
            module M

            type R = {{ a : Int, n : Int }}

            bumpN : Int -> R -> R
            let bumpN k rec =
              if k <= 0 then rec else bumpN (k - 1) {{ rec with n = rec.n + 1 }}

            getN : R -> Int
            let getN rec = rec.n

            public main : Runtime -> Unit / {{ Console }}
            let main rt = rt.console.writeLine (Int.toString (getN (bumpN {k} {{ a = 0, n = 0 }})))
        "#}
    };
    let (code_a, out_a, allocs_a) = run_counted(&prog(50));
    let (code_b, out_b, allocs_b) = run_counted(&prog(100));
    assert_eq!((code_a, out_a.trim()), (0, "50"));
    assert_eq!((code_b, out_b.trim()), (0, "100"));
    assert_eq!(
        allocs_a, allocs_b,
        "in-place update allocates the same regardless of update count \
         (50→{allocs_a}, 100→{allocs_b})"
    );
}

#[test]
fn record_update_copies_a_shared_record() {
    // When the record is read again after the update, it is shared, so the update
    // must copy it — one extra allocation versus the unique case.
    let prog = |body: &str| {
        formatdoc! {r#"
            module M

            type R = {{ a : Int, n : Int }}

            bump : R -> R
            let bump rec =
              if rec.n < 0 then bump {{ rec with n = 0 }}
              else {{ rec with n = rec.n + 1 }}

            getN : R -> Int
            let getN rec = rec.n

            use : R -> Int
            let use rec = {body}

            public main : Runtime -> Unit / {{ Console }}
            let main rt = rt.console.writeLine (Int.toString (use {{ a = 0, n = 10 }}))
        "#}
    };
    // Unique: `rec` flows only into `bump`, updated in place.
    let (code_u, out_u, allocs_u) = run_counted(&prog("getN (bump rec)"));
    assert_eq!((code_u, out_u.trim()), (0, "11"));
    // Shared: `rec` is also read directly, so `bump` copies it.
    let (code_s, out_s, allocs_s) = run_counted(&prog("getN (bump rec) + getN rec"));
    assert_eq!((code_s, out_s.trim()), (0, "21")); // 11 + 10
    assert_eq!(
        allocs_s - allocs_u,
        1,
        "the shared update copies the record once (unique={allocs_u}, shared={allocs_s})"
    );
}

#[test]
fn reuse_recycles_a_unique_list_but_copies_a_shared_one() {
    // Unique: the list flows straight into `inc`, which recycles each cons cell
    // in place — no fresh cons cells are allocated by `inc`.
    let unique = reuse_program("sum (inc xs)");
    let (code_u, out_u, allocs_u) = run_counted(&unique);
    assert_eq!(code_u, 0, "unique program exits cleanly (no leak)");
    assert_eq!(out_u.trim(), "1325"); // sum (2..=51)

    // Shared: `xs` is read again by `sum xs`, so it is not unique when `inc`
    // runs; `inc` must allocate fresh cons cells (the rc==1 guard falls back to a
    // copy), one per element.
    let shared = reuse_program("sum (inc xs) + sum xs");
    let (code_s, out_s, allocs_s) = run_counted(&shared);
    assert_eq!(code_s, 0, "shared program exits cleanly (no leak)");
    assert_eq!(out_s.trim(), "2600"); // 1325 + sum (1..=50)

    // Everything else (building the list, the runtime, the result string) is the
    // same; the difference is exactly the 50 cons cells `inc` had to allocate in
    // the shared case but recycled in place in the unique case.
    assert_eq!(
        allocs_s - allocs_u,
        50,
        "shared map allocates 50 cons cells the unique map recycles \
         (unique={allocs_u}, shared={allocs_s})"
    );
}

// --- Drop specialization: inlined drops of monomorphic data cells ----------

#[test]
fn drop_of_a_monomorphic_record_is_inlined() {
    // `p` is a closed-record let-local dropped (unused) at its last point; its
    // release is inlined — a reference-count decrement and a branch on zero — so
    // the function carries a `brif`. The body has no `if`, so the only possible
    // source of a branch is the specialized drop.
    let src = indoc! {r#"
        module M

        type R = { a : Int, b : Int }

        mk : Int -> R
        let mk n = { a = n, b = n }

        f : Int -> Int
        let f n =
          let p = mk n
          n
    "#};
    let ir = function_ir(src, "f").join("\n");
    assert!(ir.contains("brif"), "the inlined record drop branches on the refcount:\n{ir}");
}

#[test]
fn drop_of_a_tuple_is_inlined() {
    let src = indoc! {r#"
        module M

        pair : Int -> Int * Int
        let pair n = (n, n)

        f : Int -> Int
        let f n =
          let p = pair n
          n
    "#};
    let ir = function_ir(src, "f").join("\n");
    assert!(ir.contains("brif"), "the inlined tuple drop branches on the refcount:\n{ir}");
}

#[test]
fn drop_of_a_list_is_inlined_with_a_runtime_dead_path() {
    // A `List` is a known data type, so its drop is inlined: a tag-check and an
    // in-place reference-count decrement (each a `brif`), releasing the cell's
    // children through the runtime (`fai_drop_dead`) only on the dead path. The
    // body has no `if`, so any `brif` comes from the inlined drop.
    let src = indoc! {r#"
        module M

        g : Int -> Int
        let g n =
          let xs = [n]
          n
    "#};
    let ir = function_ir(src, "g").join("\n");
    assert!(ir.contains("brif"), "the inlined list drop branches on the tag and refcount:\n{ir}");
}

#[test]
fn drop_of_a_string_leaf_is_inlined() {
    // A `String` is a boxed leaf (no reference-counted children), so its drop is
    // inlined: an in-place decrement and a free on the dead path (a `brif`), no
    // descriptor scan. The body has no `if`, so any `brif` is the inlined drop.
    let src = indoc! {r#"
        module M

        f : Int -> Int
        let f n =
          let s = Int.toString n
          n
    "#};
    let ir = function_ir(src, "f").join("\n");
    assert!(ir.contains("brif"), "the inlined leaf drop branches on the refcount:\n{ir}");
}

#[test]
fn dup_of_an_always_boxed_value_omits_the_tag_check() {
    // `s` is used twice, so it is duplicated; a `String` is always boxed, so the
    // increment is unconditional. Tuple allocation may branch on a pool hit, but
    // no operation needs to inspect a value's immediate tag bit.
    let src = indoc! {r#"
        module M

        g : String -> String * String
        let g s = (s, s)
    "#};
    let ir = function_ir(src, "g").join("\n");
    assert!(!has_immediate_bit_test(&ir), "an always-boxed dup needs no tag-bit check:\n{ir}");
}

#[test]
fn dup_of_a_polymorphic_value_is_tag_checked() {
    // `x` is used twice, so it is duplicated; a polymorphic value may be an
    // immediate or a boxed cell, so the increment is guarded by a tag-check
    // (`band_imm` before `brif`). (A
    // monomorphic raw `Int` local is, by contrast, a no-op dup — see
    // `raw_int_local_dup_and_drop_are_no_ops`.)
    let src = indoc! {r#"
        module M

        g : 'a -> 'a * 'a
        let g x = (x, x)
    "#};
    let ir = function_ir(src, "g").join("\n");
    assert!(
        has_immediate_bit_test(&ir) && ir.contains("brif"),
        "a polymorphic dup is guarded by a tag-check:\n{ir}"
    );
}

// --- Drop specialization: behavioral leak/correctness matrix ----------------
// Each program drops a monomorphic data cell through the inlined path; a clean
// (code 0) exit is the runtime's end-of-run leak check, so it proves the cell —
// and its reference-counted children — were released exactly once.

#[test]
fn inlined_drop_frees_a_records_boxed_child() {
    // The record owns a `String`; dropping the record must free it (no leak).
    let src = indoc! {r#"
        module M

        type R = { name : String, n : Int }

        make : String -> R
        let make s = { name = s, n = 5 }

        public main : Runtime -> Unit / { Console }
        let main r =
          let rec = make "hello"
          r.console.writeLine (Int.toString rec.n)
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "5\n"));
}

#[test]
fn inlined_drop_of_a_tuple_with_a_boxed_element() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let t = ("hi", 5)
          let (s, n) = t
          r.console.writeLine (s ++ Int.toString n)
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "hi5\n"));
}

#[test]
fn inlined_drop_of_an_all_immediate_record() {
    // No boxed fields: the inlined drop is a bare decrement-and-free, no child
    // drops at all.
    let src = indoc! {r#"
        module M

        type Flags = { a : Bool, b : Bool }

        mkFlags : Bool -> Flags
        let mkFlags x = { a = x, b = x }

        public main : Runtime -> Unit / { Console }
        let main r =
          let f = mkFlags true
          r.console.writeLine (if f.a then "yes" else "no")
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "yes\n"));
}

#[test]
fn inlined_drop_of_a_nested_record_releases_the_inner_cell() {
    // The outer drop is inlined; the inner record field is released through the
    // runtime drop (no inline recursion), which in turn frees its String.
    let src = indoc! {r#"
        module M

        type Inner = { s : String }
        type Outer = { inner : Inner, k : Int }

        public main : Runtime -> Unit / { Console }
        let main r =
          let o = { inner = { s = "deep" }, k = 1 }
          r.console.writeLine o.inner.s
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "deep\n"));
}

#[test]
fn inlined_drop_in_tail_position_of_a_loop() {
    // A tail-recursive loop builds and discards a record each iteration; the drop
    // sits in tail position (before the back-edge), exercising the tail emitter.
    let src = indoc! {r#"
        module M

        type R = { a : Int, b : Int }

        sumR : Int -> Int -> Int
        let sumR n acc =
          if n <= 0 then acc
          else
            let p = { a = n, b = n }
            sumR (n - 1) (acc + p.a)

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (sumR 5 0))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "15\n"));
}

#[test]
fn inlined_drop_of_a_shared_record_decrements_without_freeing() {
    // `p` is aliased, so it is shared (rc > 1) when the first drop runs: that
    // inlined drop must only decrement; the last reference's drop frees it.
    let src = indoc! {r#"
        module M

        type R = { a : Int, b : Int }

        public main : Runtime -> Unit / { Console }
        let main r =
          let p = { a = 10, b = 20 }
          let q = p
          r.console.writeLine (Int.toString (p.a + q.b))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "30\n"));
}

// --- Inlined drop of variable-shape data (List/ADT) and boxed leaves ---------
// Each program discards a value through the inlined data/leaf drop path; a clean
// (code 0) exit is the runtime's end-of-run leak check, proving the cell — and
// its reference-counted children — were released exactly once.

#[test]
fn inlined_drop_of_a_list_frees_cells_and_elements() {
    // The list (boxed cons cells) owns boxed `String` elements; dropping it must
    // free every cell and every element.
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let xs = ["a", "b", "c"]
          r.console.writeLine "ok"
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "ok\n"));
}

#[test]
fn inlined_drop_of_an_adt_value() {
    // A boxed `Some` cell owning a boxed child, dropped unused.
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let x = Some "wrapped"
          r.console.writeLine "ok"
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "ok\n"));
}

#[test]
fn inlined_drop_of_a_nullary_constructor_is_a_no_op() {
    // `None` is an immediate (a nullary constructor), so the tag-checked data drop
    // must take the immediate branch and do nothing — no spurious free.
    let src = indoc! {r#"
        module M

        none : Option String
        let none = None

        public main : Runtime -> Unit / { Console }
        let main r =
          let x = none
          r.console.writeLine "ok"
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "ok\n"));
}

#[test]
fn unused_float_local_is_unboxed_and_leak_free() {
    // An unused scalar `Float` local is an unboxed `f64` (no allocation, no
    // reference count): it exits cleanly and adds zero allocations over a baseline
    // without it.
    let with_float = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let x = 1.5
          r.console.writeLine "ok"
    "#};
    let baseline = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          r.console.writeLine "ok"
    "#};
    let (code, out, allocs) = run_counted(with_float);
    assert_eq!((code, out.as_str()), (0, "ok\n"));
    let (_, _, base_allocs) = run_counted(baseline);
    assert_eq!(allocs, base_allocs, "an unboxed float local allocates nothing");
}

#[test]
fn first_class_float_param_function_is_leak_free() {
    // A float-parameter function that only inspects its argument is borrow-eligible
    // AND used first-class (applied via `apply_n` through its closure wrapper). The
    // wrapper must unbox the boxed float argument and release its box exactly once
    // (float-slot handling supersedes the borrow drop) — no leak, no double free.
    let src = indoc! {r#"
        module M

        isPositive : Float -> Bool
        let isPositive x = x > 0.0

        public main : Runtime -> Unit / { Console }
        let main runtime =
          let check = isPositive
          runtime.console.writeLine (if check 1.5 then "yes" else "no")
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "yes\n"));
}

#[test]
fn inlined_drop_of_a_string_leaf() {
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let s = Int.toString 42
          r.console.writeLine "ok"
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "ok\n"));
}

#[test]
fn inlined_drop_of_a_recursive_adt_parameter() {
    // A binary-trees-shaped traversal: `count` drops its `Tree` *parameter* at the
    // match's last use. Parameter types reach codegen through the `var_tys`
    // pre-pass, so the node drop is the inlined data path (not a runtime fallback);
    // a clean exit proves every allocated node was freed.
    let src = indoc! {r#"
        module M

        type Tree =
          | Leaf
          | Node Tree Tree

        build : Int -> Tree
        let build n =
          if n <= 0 then Leaf else Node (build (n - 1)) (build (n - 1))

        count : Tree -> Int
        let count t =
          match t with
          | Leaf -> 0
          | Node l r -> 1 + count l + count r

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (count (build 5)))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "31\n"));
}

#[test]
fn inlined_drop_of_a_shared_list_does_not_double_free() {
    // The list is aliased, so it is shared when the first drop runs: the inlined
    // data drop must only decrement; the last reference frees it (and its cells).
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let xs = ["x", "y"]
          let ys = xs
          r.console.writeLine (Int.toString (List.length xs + List.length ys))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "4\n"));
}

#[test]
fn inlined_drop_of_a_deep_list_is_stack_safe() {
    // A long list dropped at once: the inlined decrement reaches zero and hands
    // the dead cell to `fai_drop_dead`, which drains the spine iteratively — so a
    // structure far deeper than the native stack still releases without overflow.
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let xs = List.range 0 200000
          r.console.writeLine "ok"
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "ok\n"));
}

// --- Inline integer primitives: emitted IR shape ----------------------------
// With the register int ABI, a monomorphic-`Int` function's parameters are raw
// untagged `i64`s, so the hot integer/boolean primitives compile to **bare**
// native machine ops in the entry — no immediate tag guard, no 63-bit fit check,
// no boxing, and no runtime fallback (the result stays a raw 64-bit value).
// `entry_ir` inspects the entry alone (the first-class bridging wrapper, which
// boxes/untags at the uniform ABI boundary, is excluded). The tagged guarded path
// with the runtime fallback survives for the int-erased mutual-recursion combined
// functions, exercised behaviorally by the mutual-recursion tests.
// `function_ir` shows pre-optimization IR, where a runtime callee is a numbered
// external reference (`fn0`), not its symbol name.

#[test]
fn integer_add_is_a_bare_native_op_on_raw_operands() {
    // With unboxed (raw `i64`) operands — the register int ABI — addition is a
    // single bare native `iadd`: no immediate guard, no 63-bit fit check, and no
    // runtime fallback (the result stays a raw 64-bit value).
    let src = indoc! {r#"
        module M

        f : Int -> Int -> Int
        let f x y = x + y
    "#};
    let ir = entry_ir(src, "f");
    assert!(ir.contains("iadd"), "bare native add:\n{ir}");
    assert!(!ir.contains("sadd_overflow"), "no 63-bit fit check on raw operands:\n{ir}");
    assert!(!ir.contains("brif"), "no immediate-operand guard on raw operands:\n{ir}");
    assert!(!ir.contains("call fn0"), "no runtime fallback on raw operands:\n{ir}");
}

#[test]
fn integer_comparison_is_a_bare_native_op_on_raw_operands() {
    let src = indoc! {r#"
        module M

        g : Int -> Int -> Bool
        let g x y = x < y
    "#};
    let ir = entry_ir(src, "g");
    assert!(ir.contains("icmp"), "bare native comparison:\n{ir}");
    assert!(!ir.contains("brif"), "no immediate-operand guard on raw operands:\n{ir}");
    assert!(!ir.contains("call fn0"), "no runtime fallback on raw operands:\n{ir}");
}

#[test]
fn integer_equality_is_a_bare_native_op_on_raw_operands() {
    let src = indoc! {r#"
        module M

        e : Int -> Int -> Bool
        let e x y = x = y
    "#};
    let ir = entry_ir(src, "e");
    assert!(ir.contains("icmp"), "bare native equality:\n{ir}");
    assert!(!ir.contains("brif"), "no immediate-operand guard on raw operands:\n{ir}");
    assert!(!ir.contains("call fn0"), "no runtime fallback on raw operands:\n{ir}");
}

#[test]
fn char_equality_is_inlined_without_a_guard_or_fallback() {
    // Char is unconditionally immediate, so equality is a bare `icmp eq` with no
    // guard branch and no runtime call. The body has no `if`, so the absence of
    // any `brif` confirms the bare inline path.
    let src = indoc! {r#"
        module M

        ceq : Char -> Char -> Bool
        let ceq a b = a = b
    "#};
    let ir = function_ir(src, "ceq").join("\n");
    assert!(ir.contains("icmp"), "inline native equality:\n{ir}");
    assert!(!ir.contains("brif"), "no guard for an always-immediate type:\n{ir}");
    // Match the call *instruction* (`call fn0`), not a bare "call": the Windows
    // calling-convention name (`windows_fastcall`) in the function signature
    // contains the substring "call".
    assert!(!ir.contains("call fn0"), "no runtime fallback for an always-immediate type:\n{ir}");
}

#[test]
fn integer_division_on_raw_operands_drops_the_fit_check() {
    // With raw operands a variable divisor needs no 63-bit fit check (the result
    // stays a raw 64-bit value): a native sdiv guarded only by the zero-divisor
    // branch (to the located runtime fault) and the `b == -1` branch (which yields
    // `0 - a`, matching wrapping_div and dodging sdiv's INT_MIN/-1 trap).
    let src = indoc! {r#"
        module M

        d : Int -> Int -> Int
        let d x y = x / y
    "#};
    let ir = entry_ir(src, "d");
    assert!(ir.contains("sdiv"), "native division:\n{ir}");
    assert!(!ir.contains("sadd_overflow"), "no 63-bit fit check on raw operands:\n{ir}");
    assert!(ir.contains("brif"), "zero-divisor and -1 guards:\n{ir}");
    assert!(ir.contains("call fn0"), "located zero-divisor fault retained:\n{ir}");
}

#[test]
fn integer_remainder_on_raw_operands() {
    // A variable divisor: a native srem behind the zero and `-1` guards; a
    // remainder never needs a fit check.
    let src = indoc! {r#"
        module M

        r : Int -> Int -> Int
        let r x y = x % y
    "#};
    let ir = entry_ir(src, "r");
    assert!(ir.contains("srem"), "native remainder:\n{ir}");
    assert!(!ir.contains("sadd_overflow"), "a remainder needs no fit check:\n{ir}");
    assert!(ir.contains("brif"), "zero-divisor and -1 guards:\n{ir}");
    assert!(ir.contains("call fn0"), "located zero-divisor fault retained:\n{ir}");
}

#[test]
fn division_by_a_constant_power_of_two_is_a_bare_shift() {
    // On a raw operand a constant power-of-two divisor strength-reduces to a
    // bias-corrected arithmetic shift with no guards or fallback at all: no native
    // sdiv, no fit check, no immediate guard, no runtime call. The bias's logical
    // shift (`ushr`) marks the strength-reduced path.
    let src = indoc! {r#"
        module M

        d : Int -> Int
        let d x = x / 2
    "#};
    let ir = entry_ir(src, "d");
    assert!(!ir.contains("sdiv"), "no native division for a power of two:\n{ir}");
    assert!(!ir.contains("sadd_overflow"), "no fit check for a power of two:\n{ir}");
    assert!(ir.contains("ushr"), "strength-reduced via the sign-bias shift:\n{ir}");
    assert!(!ir.contains("brif"), "no dividend guard on a raw operand:\n{ir}");
    assert!(!ir.contains("call fn0"), "no runtime fallback on a raw operand:\n{ir}");
}

#[test]
fn remainder_by_a_constant_power_of_two_is_a_bare_shift() {
    // The power-of-two remainder is `x - (q << k)`: no native srem, no guard, no
    // fallback; the bias shift (`ushr`) marks the strength-reduced quotient.
    let src = indoc! {r#"
        module M

        r : Int -> Int
        let r x = x % 2
    "#};
    let ir = entry_ir(src, "r");
    assert!(!ir.contains("srem"), "no native remainder for a power of two:\n{ir}");
    assert!(ir.contains("ushr"), "strength-reduced via the sign-bias shift:\n{ir}");
    assert!(!ir.contains("brif"), "no dividend guard on a raw operand:\n{ir}");
    assert!(!ir.contains("call fn0"), "no runtime fallback on a raw operand:\n{ir}");
}

#[test]
fn division_by_a_nonzero_constant_is_a_bare_native_op() {
    // A constant (non-power-of-two) divisor is statically nonzero and never -1, so
    // on a raw operand the native sdiv carries no guards and no fallback at all.
    let src = indoc! {r#"
        module M

        d : Int -> Int
        let d x = x / 3
    "#};
    let ir = entry_ir(src, "d");
    assert!(ir.contains("sdiv"), "native division by the constant:\n{ir}");
    assert!(!ir.contains("sadd_overflow"), "no fit check for a constant divisor:\n{ir}");
    assert!(!ir.contains("brif"), "no dividend guard on a raw operand:\n{ir}");
    assert!(!ir.contains("call fn0"), "no runtime fallback on a raw operand:\n{ir}");
}

#[test]
fn remainder_by_a_nonzero_constant_is_a_bare_native_op() {
    let src = indoc! {r#"
        module M

        r : Int -> Int
        let r x = x % 3
    "#};
    let ir = entry_ir(src, "r");
    assert!(ir.contains("srem"), "native remainder by the constant:\n{ir}");
    assert!(!ir.contains("brif"), "no dividend guard on a raw operand:\n{ir}");
    assert!(!ir.contains("call fn0"), "no runtime fallback on a raw operand:\n{ir}");
}

#[test]
fn division_by_a_literal_zero_stays_an_out_of_line_call() {
    // A literal zero divisor must fault with the located message, so it keeps the
    // plain runtime call: no inline guard and no native division.
    let src = indoc! {r#"
        module M

        d : Int -> Int
        let d x = x / 0
    "#};
    let ir = entry_ir(src, "d");
    assert!(ir.contains("call fn0"), "division by zero is a runtime call:\n{ir}");
    assert!(!ir.contains("sdiv"), "no native division for a zero divisor:\n{ir}");
}

// --- Register calling convention: emitted IR shape --------------------------
// A saturated direct call to a known top-level function passes its arguments in
// registers (the call's operands are the values themselves), skipping the
// argument-array spill that the uniform `apply_n` path still uses. `function_ir`
// shows the pre-optimization IR, where `stack_store` is the spill instruction.

#[test]
fn direct_call_passes_arguments_in_registers_without_a_spill() {
    // `run a b = add a b` is a saturated direct call to `add`: the value arguments
    // are passed in registers, so no argument array is spilled (`stack_store`).
    let src = indoc! {r#"
        module M

        let add x y = x + y

        let run a b = add a b
    "#};
    let ir = function_ir(src, "run").join("\n");
    assert!(ir.contains("call fn0"), "the callee is called directly:\n{ir}");
    assert!(!ir.contains("stack_store"), "a direct call spills no argument array:\n{ir}");
}

#[test]
fn first_class_application_still_spills_an_argument_array() {
    // An application of a function-typed parameter routes through `fai_apply_n`,
    // which marshals a uniform argument array — so the spill (`stack_store`) is
    // retained for the first-class path, the counterpart to the direct path above.
    let src = indoc! {r#"
        module M

        let run f x = f x x
    "#};
    let ir = function_ir(src, "run").join("\n");
    assert!(ir.contains("stack_store"), "a first-class application spills its args:\n{ir}");
}

// --- Inline integer primitives: value correctness across the 63-bit boundary -
// These evaluate constant or variable integer expressions whose operands and
// results straddle the 63-bit immediate range, and check the printed value. The
// raw inline arithmetic computes the exact (wrapping) result regardless of
// magnitude; a value beyond the immediate range is boxed only when it crosses a
// uniform slot (here, when handed to `Int.toString` for rendering). A clean
// (code 0) exit also asserts no leak.

/// Runs `main` printing `Int.toString (expr)` and returns `(exit, output)`.
fn int_out(expr: &str) -> (i32, String) {
    run(&main_printing(&format!("Int.toString ({expr})")))
}

#[test]
fn add_at_the_max_immediate_is_exact() {
    // 2^62 - 1 is the largest immediate; adding 0 keeps it in range.
    let (code, out) = int_out("4611686018427387903 + 0");
    assert_eq!((code, out.as_str()), (0, "4611686018427387903\n"));
}

#[test]
fn add_overflowing_the_immediate_is_exact() {
    // 2^62 - 1 + 1 = 2^62 no longer fits the 63-bit immediate; the raw sum is exact
    // (boxed only when rendered).
    let (code, out) = int_out("4611686018427387903 + 1");
    assert_eq!((code, out.as_str()), (0, "4611686018427387904\n"));
}

#[test]
fn add_of_two_maxima_is_exact_without_i64_overflow() {
    // 2^62 - 1 doubled is 2^63 - 2: fits i64 but not the 63-bit immediate, and the
    // raw sum carries it exactly.
    let (code, out) = int_out("4611686018427387903 + 4611686018427387903");
    assert_eq!((code, out.as_str()), (0, "9223372036854775806\n"));
}

#[test]
fn subtraction_reaches_the_min_immediate() {
    // -(2^62 - 1) - 1 = -2^62, the smallest immediate.
    let (code, out) = int_out("(0 - 4611686018427387903) - 1");
    assert_eq!((code, out.as_str()), (0, "-4611686018427387904\n"));
}

#[test]
fn multiplication_wraps_like_the_runtime() {
    // The product overflows i64; the raw `imul` wraps, matching the runtime's
    // `wrapping_mul`.
    let expected = 3_037_000_500_i64.wrapping_mul(3_037_000_500);
    let (code, out) = int_out("3037000500 * 3037000500");
    assert_eq!((code, out.as_str()), (0, format!("{expected}\n").as_str()));
}

#[test]
fn logical_shift_right_of_negative_one_is_exact() {
    // shiftRightLogical (-1) 1 = 2^63 - 1, beyond the 63-bit immediate; the raw
    // shift carries it exactly.
    let (code, out) = int_out("Int.shiftRightLogical (0 - 1) 1");
    assert_eq!((code, out.as_str()), (0, "9223372036854775807\n"));
}

#[test]
fn bitwise_and_across_the_immediate_boundary() {
    // 2^62 exceeds the immediate; the raw `and` with 1 clears the low bit, giving 0.
    let (code, out) = int_out("Int.and 4611686018427387904 1");
    assert_eq!((code, out.as_str()), (0, "0\n"));
}

#[test]
fn bitwise_xor_computes_correctly() {
    let (code, out) = int_out("Int.xor 6 3");
    assert_eq!((code, out.as_str()), (0, "5\n"));
}

#[test]
fn complement_computes_correctly() {
    let (code, out) = int_out("Int.complement 0");
    assert_eq!((code, out.as_str()), (0, "-1\n"));
}

#[test]
fn equality_of_two_large_integers() {
    // Both operands exceed the 63-bit immediate (2^62); raw equality is a bare
    // comparison of the values.
    let (code, out) =
        run(&main_printing("if 4611686018427387904 = 4611686018427387904 then \"eq\" else \"ne\""));
    assert_eq!((code, out.as_str()), (0, "eq\n"));
}

#[test]
fn comparison_of_two_large_integers() {
    // Both operands exceed the immediate; raw `<` is a bare native comparison.
    let (code, out) =
        run(&main_printing("if 4611686018427387904 < 4611686018427387905 then \"lt\" else \"ge\""));
    assert_eq!((code, out.as_str()), (0, "lt\n"));
}

#[test]
fn boolean_not_and_inequality_are_inlined() {
    let (code, out) = run(&main_printing("if not (true <> true) then \"y\" else \"n\""));
    assert_eq!((code, out.as_str()), (0, "y\n"));
}

#[test]
fn boolean_equality_on_the_fast_path() {
    let (code, out) = run(&main_printing("if true = true then \"y\" else \"n\""));
    assert_eq!((code, out.as_str()), (0, "y\n"));
}

// --- Inline integer division and remainder: per-path behavior ----------------
// `int_out` evaluates a constant expression, so a literal divisor exercises the
// constant paths (power-of-two strength reduction, or the guard-elided native
// op); `var_divrem` routes the operands through a two-argument function, so the
// divisor is a variable and the general path runs (on raw operands: a zero-divisor
// branch to the located fault and a `b == -1` branch, no fit check).

/// Runs `a <op> b` (op `/` or `%`) through a two-argument function — a variable
/// divisor, the general inline path — printing the result.
fn var_divrem(op: char, a: &str, b: &str) -> (i32, String) {
    let src = formatdoc! {r#"
        module M

        f : Int -> Int -> Int
        let f a b = a {op} b

        public main : Runtime -> Unit / {{ Console }}
        let main runtime = runtime.console.writeLine (Int.toString (f ({a}) ({b})))
    "#};
    run(&src)
}

#[test]
fn power_of_two_division_truncates_positive_and_negative_dividends() {
    // The bias-corrected shift truncates toward zero for either sign.
    let (code, out) = int_out("7 / 2");
    assert_eq!((code, out.as_str()), (0, "3\n"));
    let (code, out) = int_out("(0 - 7) / 2");
    assert_eq!((code, out.as_str()), (0, "-3\n"));
    let (code, out) = int_out("(0 - 8) / 2");
    assert_eq!((code, out.as_str()), (0, "-4\n"));
    let (code, out) = int_out("(0 - 100) / 8");
    assert_eq!((code, out.as_str()), (0, "-12\n"));
    let (code, out) = int_out("100 / 4");
    assert_eq!((code, out.as_str()), (0, "25\n"));
}

#[test]
fn power_of_two_remainder_follows_the_dividend_sign() {
    let (code, out) = int_out("7 % 2");
    assert_eq!((code, out.as_str()), (0, "1\n"));
    let (code, out) = int_out("(0 - 7) % 2");
    assert_eq!((code, out.as_str()), (0, "-1\n"));
    let (code, out) = int_out("(0 - 8) % 2");
    assert_eq!((code, out.as_str()), (0, "0\n"));
    let (code, out) = int_out("(0 - 100) % 8");
    assert_eq!((code, out.as_str()), (0, "-4\n"));
}

#[test]
fn constant_division_truncates_positive_and_negative_dividends() {
    let (code, out) = int_out("7 / 3");
    assert_eq!((code, out.as_str()), (0, "2\n"));
    let (code, out) = int_out("(0 - 7) / 3");
    assert_eq!((code, out.as_str()), (0, "-2\n"));
    let (code, out) = int_out("7 % 3");
    assert_eq!((code, out.as_str()), (0, "1\n"));
    let (code, out) = int_out("(0 - 7) % 3");
    assert_eq!((code, out.as_str()), (0, "-1\n"));
}

#[test]
fn division_by_one_is_the_identity() {
    let (code, out) = int_out("(0 - 42) / 1");
    assert_eq!((code, out.as_str()), (0, "-42\n"));
    let (code, out) = int_out("42 % 1");
    assert_eq!((code, out.as_str()), (0, "0\n"));
}

#[test]
fn large_dividend_with_a_constant_divisor_is_exact() {
    // A dividend beyond the 63-bit immediate (2^62) divides exactly on the raw
    // constant paths (power-of-two shift and the guard-elided native op).
    let (code, out) = int_out("4611686018427387904 / 2");
    assert_eq!((code, out.as_str()), (0, "2305843009213693952\n")); // 2^61
    let (code, out) = int_out("4611686018427387904 / 3");
    assert_eq!((code, out.as_str()), (0, "1537228672809129301\n"));
    let (code, out) = int_out("4611686018427387904 % 3");
    assert_eq!((code, out.as_str()), (0, "1\n"));
}

#[test]
fn variable_division_and_remainder_compute_correctly() {
    let (code, out) = var_divrem('/', "20", "5");
    assert_eq!((code, out.as_str()), (0, "4\n"));
    let (code, out) = var_divrem('%', "20", "7");
    assert_eq!((code, out.as_str()), (0, "6\n"));
    let (code, out) = var_divrem('/', "0 - 20", "7");
    assert_eq!((code, out.as_str()), (0, "-2\n"));
    let (code, out) = var_divrem('%', "0 - 20", "7");
    assert_eq!((code, out.as_str()), (0, "-6\n"));
}

#[test]
fn variable_division_of_min_by_negative_one_wraps() {
    // -2^62 / -1 = 2^62 (wrapping): the raw general path's `b == -1` branch yields
    // `0 - a`, matching wrapping_div and dodging sdiv's INT_MIN/-1 trap.
    let (code, out) = var_divrem('/', "0 - 4611686018427387904", "0 - 1");
    assert_eq!((code, out.as_str()), (0, "4611686018427387904\n")); // 2^62
    // The companion remainder is 0.
    let (code, out) = var_divrem('%', "0 - 4611686018427387904", "0 - 1");
    assert_eq!((code, out.as_str()), (0, "0\n"));
}

#[test]
fn variable_division_of_large_operands_is_exact() {
    // Operands beyond the 63-bit immediate divide exactly on the raw general path.
    let (code, out) = var_divrem('/', "9223372036854775806", "4611686018427387904");
    assert_eq!((code, out.as_str()), (0, "1\n")); // (2^63-2) / 2^62 = 1
}

// --- Unboxed monomorphic `Int`: behavior, allocation, and safety -------------
// A monomorphic `Int` flows as a raw, untagged `i64` in registers/locals (the
// register ABI), tagged/boxed only where it crosses a uniform slot. These check
// the bellwethers run correctly and leak-free, that a raw loop allocates nothing
// per iteration, that full 64-bit values survive, and the safety invariant that a
// raw int local is never treated as a heap pointer.

#[test]
fn fib_recursive_runs_and_is_leak_free() {
    // Non-tail recursion with raw int parameters/results: each call passes and
    // returns a raw `i64`, and the two recursive results add with a bare op. A
    // clean exit also asserts no leak.
    let src = indoc! {r#"
        module M

        fib : Int -> Int
        let fib n = if n < 2 then n else fib (n - 1) + fib (n - 2)

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (fib 20))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "6765\n"));
}

#[test]
fn collatz_runs_and_is_leak_free() {
    // Uses `%`, `/` (constant power of two), `*`, `+`, and comparisons on raw ints.
    let src = indoc! {r#"
        module M

        steps : Int -> Int -> Int
        let steps n acc =
          if n <= 1 then acc
          else if n % 2 = 0 then steps (n / 2) (acc + 1)
          else steps (3 * n + 1) (acc + 1)

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (steps 27 0))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "111\n"));
}

#[test]
fn ackermann_runs_and_is_leak_free() {
    let src = indoc! {r#"
        module M

        ack : Int -> Int -> Int
        let ack m n =
          if m = 0 then n + 1
          else if n = 0 then ack (m - 1) 1
          else ack (m - 1) (ack m (n - 1))

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (ack 2 3))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "9\n"));
}

/// A xorshift64-style state carried through a tail loop with bitwise/shift ops on
/// raw ints — the `prng_xorshift` shape. The state routinely exceeds the 63-bit
/// immediate range, but as a raw `i64` it never boxes.
fn xorshift_loop(n: i64) -> String {
    formatdoc! {r#"
        module M

        next : Int -> Int
        let next x =
          let a = Int.xor x (Int.shiftLeft x 13)
          let b = Int.xor a (Int.shiftRightLogical a 7)
          Int.xor b (Int.shiftLeft b 17)

        loop : Int -> Int -> Int -> Int
        let loop i n state =
          if i >= n then state else loop (i + 1) n (next state)

        public main : Runtime -> Unit / {{ Console }}
        let main r = r.console.writeLine (Int.toString (loop 0 {n} 88172645463325252))
    "#}
}

#[test]
fn unboxed_int_loop_allocates_independently_of_iterations() {
    // The 64-bit xorshift state stays a raw `i64` across the loop, so the program
    // allocates a constant number of cells regardless of its iteration count. A
    // regression that re-boxed the >63-bit state per step would make the count
    // scale with the iterations and fail this gate.
    let (code, _out, few) = run_counted(&xorshift_loop(10));
    assert_eq!(code, 0, "clean exit");
    let (_, _, many) = run_counted(&xorshift_loop(100_000));
    assert_eq!(
        few, many,
        "an unboxed int loop must allocate a constant number of cells (got {few} vs {many})"
    );
}

#[test]
fn raw_int_loop_preserves_a_value_beyond_the_immediate_range() {
    // A doubling loop reaches 2^62, which does not fit the 63-bit immediate; as a
    // raw `i64` it is carried and printed exactly (no truncation, no boxing).
    let src = indoc! {r#"
        module M

        double : Int -> Int -> Int
        let double i acc = if i >= 62 then acc else double (i + 1) (acc + acc)

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (double 0 1))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "4611686018427387904\n")); // 2^62
}

#[test]
fn raw_int_local_dup_and_drop_are_no_ops() {
    // SAFETY: a raw int local carries no reference count and is not a pointer, so
    // duplicating it (used twice) and dropping it must emit no tag-check branch and
    // no reference-count load/store — a tag-check could misfire on an even value
    // (low bit clear) and dereference the integer as a heap cell. The entry of
    // `g n = n + n` (n used twice, then dead) is a bare `iadd` with no `brif` and
    // no rc memory access.
    let src = indoc! {r#"
        module M

        g : Int -> Int
        let g n = n + n
    "#};
    let ir = entry_ir(src, "g");
    assert!(ir.contains("iadd"), "bare native add:\n{ir}");
    assert!(!ir.contains("brif"), "no tag-checked dup/drop on a raw int local:\n{ir}");
    assert!(!ir.contains("load"), "no reference-count access on a raw int local:\n{ir}");
    assert!(!ir.contains("store"), "no reference-count access on a raw int local:\n{ir}");
}

#[test]
fn raw_even_valued_int_local_is_dropped_without_a_pointer_access() {
    // The behavioral companion: a raw int local holding an even value (low bit
    // clear, so it would look "boxed" to a tag-check) is duplicated and dropped
    // with a clean, leak-checked exit — no wild dereference.
    let src = indoc! {r#"
        module M

        twice : Int -> Int
        let twice n = n + n

        public main : Runtime -> Unit / { Console }
        let main r =
          let x = 1000000
          r.console.writeLine (Int.toString (twice x + x))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "3000000\n"));
}

#[test]
fn int_through_a_data_field_round_trips() {
    // A raw int crosses into a record field (tagged/boxed there) and is read back
    // out unboxed to raw, including a value beyond the 63-bit immediate range.
    let src = indoc! {r#"
        module M

        type Box = { value : Int }

        public main : Runtime -> Unit / { Console }
        let main r =
          let b = { value = 4611686018427387904 + 1 }
          r.console.writeLine (Int.toString (b.value + 1))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "4611686018427387906\n")); // 2^62 + 2
}

#[test]
fn int_through_a_closure_capture_round_trips() {
    // A raw int captured into a closure environment (boxed there) is read back out.
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main r =
          let n = 5000000000000000000
          let add = fun k -> n + k
          r.console.writeLine (Int.toString (add 3))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "5000000000000000003\n"));
}

#[test]
fn int_through_a_polymorphic_position_round_trips() {
    // A raw int flows through a generic identity (a uniform/boxed position) and
    // comes back, unboxed to raw on the way out.
    let src = indoc! {r#"
        module M

        id : 'a -> 'a
        let id x = x

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (id 9000000000000000000 + 1))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "9000000000000000001\n"));
}

#[test]
fn first_class_int_function_via_the_wrapper_is_leak_free() {
    // A monomorphic int function reached first-class goes through its bridging
    // wrapper, which untags each boxed argument to a raw `i64` and re-tags/boxes the
    // raw result. The value and a leak-free exit must match the direct form.
    let src = indoc! {r#"
        module M

        inc : Int -> Int
        let inc x = x + 1

        apply : (Int -> Int) -> Int -> Int
        let apply f x = f x

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (apply inc 41))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "42\n"));
}

#[test]
fn mutually_recursive_int_functions_run_and_are_leak_free() {
    // A mutual-recursion group compiles to a combined loop with shared uniform
    // slots, which erases `Int` to keep them tagged — so its integer arithmetic
    // takes the tagged guarded path (the runtime fallback retained for that path).
    let src = indoc! {r#"
        module M

        isEven : Int -> Bool
        let isEven n = if n = 0 then true else isOdd (n - 1)

        isOdd : Int -> Bool
        let isOdd n = if n = 0 then false else isEven (n - 1)

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (if isEven 10 then "even" else "odd")
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "even\n"));
}

#[test]
fn scalar_int_argument_to_a_generic_borrowing_function_is_leak_free() {
    // A generic function borrows its (here unused) parameter; passing a >63-bit int
    // boxes it at the call boundary, and the caller must release that lent box (the
    // box is a temporary, not a named local whose drop would free it — and a raw
    // int local's drop is a no-op). A clean exit asserts the box did not leak.
    let src = indoc! {r#"
        module M

        const3 : 'a -> Int
        let const3 x = 1 + 2

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (const3 6504279590443731508))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "3\n"));
}

#[test]
fn scalar_float_argument_to_a_generic_borrowing_function_is_leak_free() {
    // The `Float` companion of the boundary-box release above: a boxed float lent to
    // a borrowed generic parameter must be freed by the caller after the call.
    let src = indoc! {r#"
        module M

        const3 : 'a -> Float
        let const3 x = 3.0

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Float.toString (const3 1.5))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "3.0\n"));
}

#[test]
fn int_contract_is_checked_eagerly() {
    // A closed `example` over int functions is evaluated by the contract harness
    // (which reaches the user functions through `apply_n`/the wrapper). A passing
    // contract leaves the program leak-free and correct.
    let src = indoc! {r#"
        module M

        sq : Int -> Int
        let sq x = x * x
        example: sq 9 = 81

        public main : Runtime -> Unit / { Console }
        let main r = r.console.writeLine (Int.toString (sq 7))
    "#};
    let (code, out) = run(src);
    assert_eq!((code, out.as_str()), (0, "49\n"));
}

// --- Inlined Array access: get/set/length/push compile to inline loads/stores ---
//
// The Cranelift IR text references imported runtime functions by index (`fn0 =
// u0:1`), not by symbol name, so these assert the inline *shape* via opcodes only
// the inline path emits — the inline bounds check (`icmp ult`), the unique-owner
// check (`icmp_imm eq … 1`), the capacity-from-size (`ushr_imm`) — never a name. A
// runtime-call lowering would emit a bare `call` with none of these. The located
// out-of-bounds abort and the leak/allocation behavior are covered end-to-end (the
// `native`/`arrays` suites). `call fn` is the call *instruction* (the Windows
// `windows_fastcall` signature text contains "call" but never "call fn").

/// Counts call instructions in a function's IR text (robust to the platform's
/// calling-convention name appearing in signature lines).
fn has_immediate_bit_test(ir: &str) -> bool {
    ir.lines().any(|line| {
        line.contains("band_imm")
            && line
                .split(';')
                .next()
                .is_some_and(|instruction| instruction.trim_end().ends_with(", 1"))
    })
}

fn call_count(ir: &str) -> usize {
    ir.matches("call fn").count()
}

/// Counts load instructions in a function's IR text (`load.i64`/`load.f64`/…).
fn load_count(ir: &str) -> usize {
    ir.matches("load.").count()
}

#[test]
fn generic_array_self_tag_is_hoisted_across_accesses() {
    // Two `unsafeGet`s on the same generic (`Array 'a`) parameter: each element read
    // must branch on the array's runtime float self-tag (raw `f64` slot vs boxed
    // word), but that tag is loop-invariant, so it is computed **once** per array
    // value and reused — not reloaded per access. The self-tag's float-array
    // descriptor is referenced via a `symbol_value`, so exactly one appears here
    // (rather than one per read). Its re-box arm (the rarer float-array case, which
    // allocates) is laid out of line as a `cold` block, keeping the hot read tight.
    let src = indoc! {r#"
        module M

        cmp2 : Array 'a -> Int -> Bool
        let cmp2 xs i = Array.unsafeGet i xs < Array.unsafeGet (i + 1) xs
    "#};
    let ir = entry_ir(src, "cmp2");
    assert_eq!(
        ir.matches("symbol_value").count(),
        1,
        "the generic self-tag is computed once for both reads, not per access:\n{ir}"
    );
    assert!(ir.contains("cold"), "the float re-box arm is laid out of line:\n{ir}");
}

#[test]
fn monomorphic_array_access_has_no_self_tag() {
    // A concrete `Array Int` access reads the slot directly (raw `i64`) with no
    // runtime float self-tag at all — so no float-array descriptor `symbol_value`.
    let src = indoc! {r#"
        module M

        cmp2 : Array Int -> Int -> Bool
        let cmp2 xs i = Array.unsafeGet i xs < Array.unsafeGet (i + 1) xs
    "#};
    let ir = entry_ir(src, "cmp2");
    assert_eq!(
        ir.matches("symbol_value").count(),
        0,
        "a monomorphic Int array needs no self-tag:\n{ir}"
    );
}

#[test]
fn array_int_get_inlines_a_bounds_checked_slot_load() {
    // `Array.unsafeGet` on an `Array Int` inlines to an unsigned bounds check + a
    // slot load brought to a raw `Int` — not a runtime call.
    let src = indoc! {r#"
        module M

        g : Int -> Array Int -> Int
        let g i a = Array.unsafeGet i a
    "#};
    let ir = entry_ir(src, "g");
    assert!(ir.contains(" ult "), "inline unsigned bounds check:\n{ir}");
    assert!(ir.contains("load"), "inline slot load:\n{ir}");
    fai_test_cases::program("bounds", src, "g", ("get", "checked", "i64"));
}

#[test]
fn array_float_get_inlines_a_raw_f64_slot_load_with_no_box_deref() {
    // `Array.unsafeGet` on an `Array Float` inlines the bounds check and reads the
    // slot directly into an `f64` register. The element is stored unboxed, so
    // there is no pointer-to-box dereference or integer-register detour.
    let src = indoc! {r#"
        module M

        g : Int -> Array Float -> Float
        let g i a = Array.unsafeGet i a
    "#};
    let ir = entry_ir(src, "g");
    assert!(ir.contains(" ult "), "inline unsigned bounds check:\n{ir}");
    assert!(ir.contains("load.f64"), "the raw slot loads directly as f64:\n{ir}");
    assert!(!ir.contains("bitcast"), "the load needs no representation conversion:\n{ir}");
    // Only the length and element slot are loaded. The caller retains the array,
    // and the slot word is the Float value rather than a pointer to a box.
    assert_eq!(load_count(&ir), 2, "one slot load, no box deref:\n{ir}");
    fai_test_cases::program("bounds", src, "g", ("get", "checked", "f64"));
}

#[test]
fn borrowed_array_loop_lengths_have_no_memory_dependencies() {
    let source = "module M\ndot : Int -> Float -> Array Float -> Array Float -> Float\nlet dot i acc xs ys = if i >= Array.length xs then acc else dot (i + 1) (acc + Array.unsafeGet i xs * Array.unsafeGet i ys) xs ys\npublic total : Array Float -> Array Float -> Float\nlet total xs ys = dot 0 0.0 xs ys\n";
    let ir = checked_entry_ir(source, "dot");
    assert_eq!(ir.matches("readonly").count(), 2, "{ir}");
}

#[test]
fn growing_array_lengths_keep_their_memory_dependency() {
    let source = "module M\nlet grow n xs = if n <= 0 then Array.length xs else grow (n - 1) (Array.push n xs)\n";
    let ir = entry_ir(source, "grow");
    assert!(!ir.contains("readonly"), "{ir}");
}

#[test]
fn layout_preserving_array_loops_load_descriptors_once() {
    let source = "module M\nlet copy n source target = if n <= 0 then target else copy (n - 1) source (Array.unsafeSet (n - 1) (Array.unsafeGet (n - 1) source) target)\n";
    let ir = entry_ir(source, "copy");
    let reads = ir
        .lines()
        .filter(|line| line.contains("load.i64") && line.trim_end().ends_with("+8"))
        .count();
    assert_eq!(reads, 2, "both array layouts survive every back-edge:\n{ir}");
}

#[test]
fn single_buffer_loops_keep_layout_predicates_local() {
    let source = "module M\nlet fill n value target = if n <= 0 then target else fill (n - 1) value (Array.unsafeSet (n - 1) value target)\n";
    let ir = entry_ir(source, "fill");
    let reads = ir
        .lines()
        .filter(|line| line.contains("load.i64") && line.trim_end().ends_with("+8"))
        .count();
    assert_eq!(reads, 2, "single-buffer scans keep the existing predicate lifetime:\n{ir}");
}

#[test]
fn an_array_bounded_integer_needs_no_boxing_overflow_guard() {
    let source = "module M\nlet append n values = if n < 0 then values else if n < Array.length values then Array.push n values else values\n";
    let ir = entry_ir(source, "append");
    assert!(!ir.contains("sadd_overflow"), "the array index fits a tagged integer:\n{ir}");
}

#[test]
fn an_unbounded_array_element_keeps_its_boxing_overflow_guard() {
    let ir = entry_ir(
        "module M\nappend : Int -> Array Int -> Array Int\nlet append n values = Array.push n values\n",
        "append",
    );
    assert!(ir.contains("sadd_overflow"), "an arbitrary Int can require a box:\n{ir}");
}

#[test]
fn empty_string_reentry_preserves_float_loop_state() {
    let source = "module M\nlet loop n x text = if n <= 0 then text else if x > 0.0 then loop (n - 1) (-x) (text ++ \"p\") else loop (n - 1) (-x) (text ++ \"n\")\npublic main : Runtime -> Unit / { Console }\nlet main runtime = runtime.console.writeLine (loop 6 1.0 \"\")\n";
    assert_eq!(run(source), (0, "pnpnpn\n".into()));
}

#[test]
fn guarded_bulk_repeat_justifies_the_first_element_read() {
    let source = "module M\nlet first n =\n  let values = Array.repeat n 7\n  if n > 0 then Array.unsafeGet 0 values else 0\n";
    let ir = entry_ir(source, "first");
    assert!(!ir.contains(" ult "), "the positive count guarantees element zero:\n{ir}");
}

#[test]
fn a_borrowed_array_stays_unchanged_when_an_owned_alias_grows() {
    let source = "module M\nlet inspect xs ys =\n  let before = Array.length xs\n  let changed = Array.push 9 ys\n  before + Array.length xs + Array.length changed\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let xs = [| 1, 2 |]\n  r.console.writeLine (Int.toString (inspect xs xs))\n";
    assert_eq!(run(source), (0, "7\n".into()));
}

#[test]
fn a_rebound_array_uses_its_current_length() {
    let source = "module M\nlet grow n xs = if n <= 0 then Array.length xs else grow (n - 1) (Array.push n xs)\npublic main : Runtime -> Unit / { Console }\nlet main r = r.console.writeLine (Int.toString (grow 7 [| |]))\n";
    assert_eq!(run(source), (0, "7\n".into()));
}

#[test]
fn array_float_set_inlines_a_raw_f64_store() {
    // `Array.unsafeSet` of a `Float` into an `Array Float` inlines the unique-owner
    // fast path storing the raw `f64` bits (an `f64const` reinterpreted to an `i64`
    // and stored), not a boxed `Float` pointer.
    let src = indoc! {r#"
        module M

        s : Int -> Array Float -> Array Float
        let s i a = Array.unsafeSet i 1.5 a
    "#};
    let ir = entry_ir(src, "s");
    assert!(ir.contains(" ult "), "inline unsigned bounds check:\n{ir}");
    assert!(ir.contains("icmp_imm"), "inline unique-owner (rc == 1) check:\n{ir}");
    assert!(ir.contains("f64const"), "the float literal is a raw f64:\n{ir}");
    assert!(ir.contains("bitcast"), "the f64 is reinterpreted to raw bits for the slot:\n{ir}");
    assert!(ir.contains("store"), "inline slot store:\n{ir}");
}

#[test]
fn array_float_push_inlines_a_raw_f64_append() {
    // `Array.push` of a `Float` onto a unique `Array Float` inlines the in-place
    // append storing the raw `f64` bits (no box), and self-tags the buffer's
    // descriptor as the float-array descriptor.
    let src = indoc! {r#"
        module M

        p : Float -> Array Float -> Array Float
        let p x a = Array.push x a
    "#};
    let ir = entry_ir(src, "p");
    assert!(ir.contains("icmp_imm"), "inline unique-owner (rc == 1) check:\n{ir}");
    assert!(ir.contains("ushr_imm"), "inline capacity-from-size:\n{ir}");
    assert!(ir.contains("bitcast"), "the f64 is reinterpreted to raw bits for the slot:\n{ir}");
    assert!(ir.contains("store"), "inline slot store (raw bits) + length bump + self-tag:\n{ir}");
}

#[test]
fn array_length_inlines_a_field_load_with_no_length_call() {
    // `Array.length` borrows its array and inlines to one field load. Neither a
    // length call nor a reference-count release belongs in this entry.
    let src = indoc! {r#"
        module M

        n : Array Int -> Int
        let n a = Array.length a
    "#};
    let ir = entry_ir(src, "n");
    assert!(ir.contains("load"), "inline length-field load:\n{ir}");
    assert_eq!(call_count(&ir), 0, "a borrowed length read needs no runtime call:\n{ir}");
}

#[test]
fn array_int_set_inlines_the_unique_store_fast_path() {
    // `Array.unsafeSet` on an `Array Int` inlines the unique-owner fast path: an
    // unsigned bounds check, a reference-count == 1 check, and an inline slot store.
    let src = indoc! {r#"
        module M

        s : Int -> Array Int -> Array Int
        let s i a = Array.unsafeSet i 0 a
    "#};
    let ir = entry_ir(src, "s");
    assert!(ir.contains(" ult "), "inline unsigned bounds check:\n{ir}");
    assert!(ir.contains("icmp_imm"), "inline unique-owner (rc == 1) check:\n{ir}");
    assert!(ir.contains("store"), "inline slot store:\n{ir}");
}

#[test]
fn array_int_push_inlines_the_append_fast_path() {
    // `Array.push` onto a unique `Array Int` inlines the in-place append fast path:
    // a reference-count == 1 check and a capacity check derived from the allocation
    // size (`ushr_imm` for the `/ 8`), then an inline slot store + length bump.
    let src = indoc! {r#"
        module M

        p : Int -> Array Int -> Array Int
        let p x a = Array.push x a
    "#};
    let ir = entry_ir(src, "p");
    assert!(ir.contains("icmp_imm"), "inline unique-owner (rc == 1) check:\n{ir}");
    assert!(ir.contains("ushr_imm"), "inline capacity-from-size:\n{ir}");
    assert!(ir.contains("store"), "inline slot store + length bump:\n{ir}");
}

// --- Inlined array allocation: pooled free-list pop + header writes -----------
//
// `Array.withCapacity` (and `empty`/`singleton`/the builders) inlines the pooled
// fast path of the allocator rather than calling `fai_array_with_capacity`: it
// pops a recycled cell from the thread-local free list (a `load` of the head, a
// `store` of the next-free pointer back) and writes the object header inline (the
// reference count, the array descriptor address via `symbol_value`, the size).
// A runtime call lowering would emit a bare `call` with none of these. The pooled
// gate / empty-list check is a `brif`; the runtime fallback (`fai_alloc_array`)
// remains for an unpooled size or an empty free list.

#[test]
fn array_with_capacity_inlines_the_pooled_alloc() {
    // A runtime capacity: the size/class are computed inline, the free-list head is
    // popped, and the header is written inline (the descriptor `symbol_value` store
    // is the tell-tale a runtime call lowering would not emit).
    let src = indoc! {r#"
        module M

        n : Int -> Array Int
        let n c = Prim.arrayWithCapacity c
    "#};
    let ir = entry_ir_std(src, "n");
    assert!(ir.contains("symbol_value"), "inline header descriptor write:\n{ir}");
    assert!(ir.contains("store"), "inline pop + header writes:\n{ir}");
    assert!(ir.contains("brif"), "the pooled / non-empty free-list gate:\n{ir}");
}

#[test]
fn array_with_capacity_constant_cap_inlines_the_pooled_alloc() {
    // A constant capacity folds the size/class to constants but still inlines the
    // pool pop + header writes (the empty `Array.empty = withCapacity 0` shape).
    let src = indoc! {r#"
        module M

        e : Unit -> Array Int
        let e u = Prim.arrayWithCapacity 0
    "#};
    let ir = entry_ir_std(src, "e");
    assert!(ir.contains("symbol_value"), "inline header descriptor write:\n{ir}");
    assert!(ir.contains("store"), "inline pop + header writes:\n{ir}");
}

#[test]
fn array_push_grow_inlines_the_buffer_alloc_and_copy() {
    // The unique-but-full grow path inlines a fresh pooled buffer (its descriptor
    // `symbol_value` header write), the doubling capacity (`select` of 4-or-2×), and
    // an element-move loop — rather than calling `fai_array_push` to grow. The
    // shared case keeps the runtime copy.
    let src = indoc! {r#"
        module M

        p : Int -> Array Int -> Array Int
        let p x a = Array.push x a
    "#};
    let ir = entry_ir(src, "p");
    assert!(ir.contains("select"), "inline doubling capacity (4 or 2x):\n{ir}");
    assert!(ir.contains("symbol_value"), "inline grown-buffer descriptor write:\n{ir}");
    assert!(ir.contains("store"), "inline element move + append:\n{ir}");
}

// --- Bounds-check elimination: redundant inline checks removed ---------------
//
// An inline `Array` access whose index a difference-bound analysis proves within
// `0..len` skips its `icmp ult` bounds check (and the unreachable abort branch). A
// dominating `i >= 0` plus `i < length` (the safe `get`/`set` shape) is provable
// intra-procedurally; an unguarded access keeps its check.

#[test]
fn dominating_guards_elide_the_get_bounds_check() {
    // `i >= 0` and `i < length xs` both dominate the access, so `unsafeGet i xs`
    // needs no inline `ult`: the only comparisons are the source guards (signed).
    let src = indoc! {r#"
        module M

        g : Int -> Array Int -> Int
        let g i xs =
          if i >= 0 then if i < Array.length xs then Array.unsafeGet i xs else 0 else 0
    "#};
    let ir = entry_ir(src, "g");
    assert!(ir.contains("load"), "the element slot is still loaded:\n{ir}");
    assert!(!ir.contains(" ult "), "the redundant unsigned bounds check is elided:\n{ir}");
    fai_test_cases::program("bounds", src, "g", ("get", "proven", "i64"));
}

#[test]
fn dominating_guards_elide_the_set_bounds_check() {
    // The safe-`set` shape: the in-place fast path is gated on uniqueness alone
    // (`icmp_imm eq … 1`), with no `ult` bounds term, when the index is proven.
    let src = indoc! {r#"
        module M

        s : Int -> Array Int -> Array Int
        let s i xs =
          if i >= 0 then if i < Array.length xs then Array.unsafeSet i 0 xs else xs else xs
    "#};
    let ir = entry_ir(src, "s");
    assert!(ir.contains("icmp_imm"), "the unique-owner (rc == 1) check is kept:\n{ir}");
    assert!(ir.contains("store"), "the inline slot store is kept:\n{ir}");
    assert!(!ir.contains(" ult "), "the redundant unsigned bounds check is elided:\n{ir}");
    fai_test_cases::program("bounds", src, "s", ("set", "proven", "i64"));
}

#[test]
fn unguarded_access_keeps_its_bounds_check() {
    // No dominating guard: the inline access must keep its `ult` check (it really
    // can fault), so elision never over-fires.
    let src = indoc! {r#"
        module M

        g : Int -> Array Int -> Int
        let g i xs = Array.unsafeGet i xs
    "#};
    let ir = entry_ir(src, "g");
    assert!(ir.contains(" ult "), "an unprovable index keeps its bounds check:\n{ir}");
    fai_test_cases::program("bounds", src, "g", ("get", "checked", "i64"));
}

#[test]
fn partial_guard_keeps_the_check() {
    // Only `i < length` (no `i >= 0`): a negative index would pass the signed guard
    // but is out of bounds, so the unsigned check must stay.
    let src = indoc! {r#"
        module M

        g : Int -> Array Int -> Int
        let g i xs = if i < Array.length xs then Array.unsafeGet i xs else 0
    "#};
    let ir = entry_ir(src, "g");
    assert!(ir.contains(" ult "), "without `i >= 0` the bounds check stays:\n{ir}");
    fai_test_cases::program("bounds", src, "g", ("get", "checked", "i64"));
}

#[test]
fn loop_index_from_zero_elides_via_entry_facts() {
    // A hand-written index loop whose only caller passes a literal `0` start: the
    // entry fact `i >= 0` plus the loop guard `i >= length xs` (giving `i < length`)
    // prove the access in range, so the per-iteration bounds check is elided.
    let src = indoc! {r#"
        module M

        dot : Int -> Int -> Array Int -> Int
        let dot i acc xs =
          if i >= Array.length xs then acc
          else dot (i + 1) (acc + Array.unsafeGet i xs) xs

        public run : Array Int -> Int
        let run xs = dot 0 0 xs
    "#};
    let ir = entry_ir(src, "dot");
    assert!(ir.contains("load"), "the element slot is still loaded:\n{ir}");
    assert!(!ir.contains(" ult "), "the per-iteration bounds check is elided:\n{ir}");
    fai_test_cases::program("bounds", src, "dot", ("get", "proven", "i64"));
}

#[test]
fn hash_bucket_mask_elides_via_entry_facts() {
    // The hash-container idiom: a private probe whose index is `h & (cap - 1)` with
    // `cap == length slots` (and `cap != 0`), so the masked index is in `0..length`
    // and its access — and the wrap-around `& (cap-1)` recursion — need no check.
    let src = indoc! {r#"
        module M

        public type Slot = Empty | Full Int

        probe : Int -> Array Slot -> Int -> Int -> Bool
        let probe h slots cap i =
          match Array.unsafeGet i slots with
          | Empty -> false
          | Full y -> if y = h then true else probe h slots cap (Int.and (i + 1) (cap - 1))

        public look : Int -> Array Slot -> Bool
        let look h slots =
          let cap = Array.length slots
          if cap = 0 then false else probe h slots cap (Int.and h (cap - 1))
    "#};
    let ir = checked_entry_ir(src, "probe");
    assert!(!ir.contains("icmp ult "), "the masked bucket access needs no bounds check:\n{ir}");
    fai_test_cases::program("bounds", src, "probe", ("get", "proven", "i64"));
}

// --- Recursive in-place sorts (result-fact / length-preservation threading) ---
//
// A hand-written quicksort and the median-of-three quicksort behind `Array.sort`
// index by parameters bounded only *relationally*: the partition pivot is a result
// fact (`pivot < hi`, returned array same length), and `hi <= len(a)` threads
// through the recursion (coinductive length preservation). With those facts the
// `partition`/`swap`/`checksum` accesses are proven in range and need no check.

/// The hand-written in-place quicksort (the `QuickSort` sample shape): `gen` builds
/// via `Array.init`, `qsort` partitions and recurses, `checksum` folds the sorted
/// array. Shared by the sort elision tests below.
const QUICKSORT_SRC: &str = r#"
module M

swap : Int -> Int -> Array Int -> Array Int
let swap i j a =
  let vi = Array.unsafeGet i a
  let vj = Array.unsafeGet j a
  Array.unsafeSet j vi (Array.unsafeSet i vj a)

partition : Int -> Int -> Int -> Array Int -> (Int * Array Int)
let partition hi j store a =
  if j >= hi - 1 then
    (store, swap store (hi - 1) a)
  else if Array.unsafeGet j a < Array.unsafeGet (hi - 1) a then
    partition hi (j + 1) (store + 1) (swap store j a)
  else
    partition hi (j + 1) store a

qsort : Int -> Int -> Array Int -> Array Int
let qsort lo hi a =
  if hi - lo <= 1 then
    a
  else
    match partition hi lo lo a with
    | (p, a2) ->
      if p - lo < hi - p - 1 then
        qsort (p + 1) hi (qsort lo p a2)
      else
        qsort lo p (qsort (p + 1) hi a2)

gen : Int -> Array Int
let gen n = Array.init n (fun k -> (k * 2654435761 + 12345) % n)

checksum : Int -> Int -> Int -> Array Int -> Int
let checksum i acc n a =
  if i >= n then acc else checksum (i + 1) (acc + i * Array.unsafeGet i a) n a

public run : Int -> Int
let run n =
  let input = gen n
  let sorted = qsort 0 (Array.length input) input
  checksum 0 0 n sorted
"#;

#[test]
fn quicksort_partition_elides_its_bounds_checks() {
    // `partition`'s `j` and `hi-1` accesses are proven from its entry facts
    // (`store <= j <= hi-1`, `hi <= len(a)`, threaded from `qsort`).
    let ir = entry_ir(QUICKSORT_SRC, "partition");
    assert!(ir.contains("load"), "the element slots are still loaded:\n{ir}");
    assert!(!ir.contains(" ult "), "partition's per-element bounds checks are elided:\n{ir}");
    fai_test_cases::program("bounds", QUICKSORT_SRC, "partition", ("get", "proven", "i64"));
}

#[test]
fn quicksort_checksum_elides_its_bounds_check() {
    // `checksum`'s `i` access is in range: `i >= 0` and `i < n <= len(a)` (the array
    // is sorted over its actual length, and `len(gen n) >= n` via `Array.init`).
    let ir = entry_ir(QUICKSORT_SRC, "checksum");
    assert!(ir.contains("load"), "the element slot is still loaded:\n{ir}");
    assert!(!ir.contains(" ult "), "checksum's per-iteration bounds check is elided:\n{ir}");
    fai_test_cases::program("bounds", QUICKSORT_SRC, "checksum", ("get", "proven", "i64"));
}

/// The comparator-free median-of-three quicksort behind the standard `Array.sort`
/// (replicated in a user module so its IR can be inspected): `sort` drives
/// `qsortOrd`, whose `partitionRangeOrd` scan is the hot, per-element path.
const MEDIAN_SORT_SRC: &str = r#"
module M

swap : Int -> Int -> Array Int -> Array Int
let swap i j arr =
  let vi = Array.unsafeGet i arr
  let vj = Array.unsafeGet j arr
  Array.unsafeSet j vi (Array.unsafeSet i vj arr)

partitionRange : Int -> Int -> Int -> Array Int -> (Int * Array Int)
let partitionRange hi j store arr =
  let hi1 = hi - 1
  if j >= hi1 then
    (store, swap store hi1 arr)
  else if Array.unsafeGet j arr <= Array.unsafeGet hi1 arr then
    partitionRange hi (j + 1) (store + 1) (swap store j arr)
  else
    partitionRange hi (j + 1) store arr

qsortOrd : Int -> Int -> Array Int -> Array Int
let qsortOrd lo hi arr =
  if hi - lo <= 1 then
    arr
  else
    match partitionRange hi lo lo arr with
    | (p, a2) ->
      if p - lo < hi - p - 1 then
        qsortOrd (p + 1) hi (qsortOrd lo p a2)
      else
        qsortOrd lo p (qsortOrd (p + 1) hi a2)

public sort : Array Int -> Array Int
let sort xs = qsortOrd 0 (Array.length xs) xs
"#;

#[test]
fn median_sort_partition_scan_elides_its_bounds_checks() {
    // The hot Lomuto scan: `hi <= len(arr)` is established directly by `sort`
    // (`hi == Array.length xs`) and threaded through `qsortOrd`'s recursion via the
    // pivot result fact, so the per-element `j`/`hi-1` accesses need no check.
    let ir = entry_ir(MEDIAN_SORT_SRC, "partitionRange");
    assert!(ir.contains("load"), "the element slots are still loaded:\n{ir}");
    assert!(!ir.contains(" ult "), "the partition scan's bounds checks are elided:\n{ir}");
    fai_test_cases::program("bounds", MEDIAN_SORT_SRC, "partitionRange", ("get", "proven", "i64"));
}

#[test]
fn quicksort_unprovable_access_still_checks() {
    // A control: an extra function indexing by a bare parameter (no facts) keeps its
    // check, so the sort elisions are not a blanket disabling.
    let src = format!(
        "{QUICKSORT_SRC}\npublic peek : Int -> Array Int -> Int\nlet peek i a = Array.unsafeGet i a\n"
    );
    let ir = entry_ir(&src, "peek");
    assert!(ir.contains(" ult "), "an unprovable index keeps its bounds check:\n{ir}");
    fai_test_cases::program("bounds", &src, "peek", ("get", "checked", "i64"));
}

// --- Inline structural hash (`Prim.hash`) ----------------------------------
//
// `Prim.hash` of an immediate/`Int`/`Float` operand compiles to an inline
// splitmix64 finalizer (bit-identical to the runtime's `mix64`) over the immediate
// fast path, keeping the out-of-line `fai_hash` only for boxed operands and the
// niche carve-out. These programs live in a `<std>/` module (via `run_std`/
// `entry_ir_std`) so the prelude-private `Prim.*` intrinsics resolve.

/// The immediate `Int` encoding (`n << 1 | 1`), the runtime's `imm_int`.
fn imm(n: i64) -> rt::Value {
    (n << 1) | 1
}

/// JIT-runs `Prim.hash <lit>` and asserts the printed hash equals the runtime
/// `fai_hash` of the value `make_input` builds (untagged from its immediate-`Int`
/// result) — pinning the inline splitmix64 against the runtime's, bit for bit.
/// `make_input` is invoked **under the shared lock, after the run**, so a boxed
/// input it allocates is created and consumed in one locked window — never held
/// across the run, where it would inflate the program's exit-time live count.
#[track_caller]
fn assert_hash_matches_runtime(lit: &str, make_input: impl FnOnce() -> rt::Value) {
    let src = formatdoc! {r#"
        module M

        public main : Runtime -> Unit / {{ Console }}
        let main rt = rt.console.writeLine (Int.toString (Prim.hash {lit}))
    "#};
    let (code, out) = run_std(&src);
    assert_eq!(code, 0, "clean (leak-free) exit for Prim.hash {lit}");
    let expected = {
        let _g = lock();
        rt::fai_hash(make_input()) >> 1
    };
    assert_eq!(out.trim(), expected.to_string(), "inline hash of {lit} matches fai_hash");
}

#[test]
fn hash_int_zero_matches_runtime() {
    assert_hash_matches_runtime("0", || imm(0));
}

#[test]
fn hash_int_one_matches_runtime() {
    assert_hash_matches_runtime("1", || imm(1));
}

#[test]
fn hash_int_negative_matches_runtime() {
    // Parenthesized: `Prim.hash -1` would parse as the infix `Prim.hash - 1`.
    assert_hash_matches_runtime("(-1)", || imm(-1));
}

#[test]
fn hash_int_max_immediate_matches_runtime() {
    // 2^62 - 1: the largest value that still fits the 63-bit immediate.
    assert_hash_matches_runtime("4611686018427387903", || imm(4611686018427387903));
}

#[test]
fn hash_int_min_immediate_matches_runtime() {
    // -2^62: the smallest value that still fits the immediate.
    assert_hash_matches_runtime("(-4611686018427387904)", || imm(-4611686018427387904));
}

#[test]
fn hash_int_boxed_overflow_matches_runtime() {
    // 2^62 overflows the immediate, so the runtime hashes it as a boxed `Int`
    // (`fai_box_int`); the inline path mixes the same full 64-bit value, so the two
    // agree.
    assert_hash_matches_runtime("4611686018427387904", || rt::fai_box_int(4611686018427387904));
}

/// JIT-runs `Prim.hash <lit> = hashAny <lit>`, where `hashAny : 'a -> Int` forces
/// the operand through the boxed, out-of-line runtime path (a type variable is
/// never the scalar-`Float` inline arm), asserting the inline `Float` hash agrees
/// with it.
#[track_caller]
fn assert_float_hash_matches_out_of_line(lit: &str) {
    let src = formatdoc! {r#"
        module M

        hashAny : 'a -> Int
        let hashAny x = Prim.hash x

        public main : Runtime -> Unit / {{ Console }}
        let main rt =
          let same = Prim.hash {lit} = hashAny {lit}
          rt.console.writeLine (if same then "ok" else "BAD")
    "#};
    let (code, out) = run_std(&src);
    assert_eq!(code, 0, "clean (leak-free) exit for float hash {lit}");
    assert_eq!(out.trim(), "ok", "inline Float hash of {lit} matches the boxed out-of-line hash");
}

#[test]
fn hash_float_matches_out_of_line() {
    assert_float_hash_matches_out_of_line("1.5");
}

#[test]
fn hash_float_zero_matches_out_of_line() {
    assert_float_hash_matches_out_of_line("0.0");
}

#[test]
fn hash_float_negative_matches_out_of_line() {
    // Parenthesized: `Prim.hash -273.15` would parse as the infix `Prim.hash - 273.15`.
    assert_float_hash_matches_out_of_line("(-273.15)");
}

#[test]
fn hash_niche_option_uses_standard_form() {
    // A niche `Option String` (`Some "foo"` is the bare string pointer) must be
    // hashed in its *standard* `Some` form — matching how it is hashed once stored
    // in a uniform slot — not as the bare payload string. `identity` launders the
    // value into standard form; the two hashes agree only if the inline path takes
    // the niche carve-out (converting to standard before hashing).
    let src = indoc! {r#"
        module M

        public main : Runtime -> Unit / { Console }
        let main rt =
          let same = Prim.hash (Some "foo") = Prim.hash (identity (Some "foo"))
          rt.console.writeLine (if same then "ok" else "BAD")
    "#};
    let (code, out) = run_std(src);
    assert_eq!(code, 0, "clean (leak-free) exit");
    assert_eq!(out.trim(), "ok", "a niche Some hashes as its standard form");
}

#[test]
fn hash_int_key_inlines_the_splitmix_finalizer() {
    // `Prim.hash` of an `Int` inlines the splitmix64 finalizer (two multiplies)
    // over the immediate fast path — no runtime `fai_hash` call.
    let src = indoc! {r#"
        module M

        h : Int -> Int
        let h k = Prim.hash k
    "#};
    let ir = entry_ir_std(src, "h");
    assert!(ir.contains("imul"), "inline splitmix64 multiplies:\n{ir}");
    assert_eq!(call_count(&ir), 0, "a raw-Int hash is fully inline (no fai_hash call):\n{ir}");
}

#[test]
fn hash_float_key_inlines_the_splitmix_finalizer() {
    // `Prim.hash` of a `Float` reinterprets the bits (`bitcast`) and inlines the
    // finalizer — no runtime call.
    let src = indoc! {r#"
        module M

        h : Float -> Int
        let h k = Prim.hash k
    "#};
    let ir = entry_ir_std(src, "h");
    assert!(ir.contains("bitcast"), "inline f64->i64 bit reinterpret:\n{ir}");
    assert!(ir.contains("imul"), "inline splitmix64 multiplies:\n{ir}");
    assert_eq!(call_count(&ir), 0, "a scalar-Float hash is fully inline (no fai_hash call):\n{ir}");
}

#[test]
fn hash_boxed_key_stays_out_of_line() {
    // `Prim.hash` of an always-boxed operand (a `String`) keeps the out-of-line
    // structural runtime call — no inline finalizer.
    let src = indoc! {r#"
        module M

        h : String -> Int
        let h k = Prim.hash k
    "#};
    let ir = entry_ir_std(src, "h");
    assert!(!ir.contains("imul"), "no inline finalizer for a boxed operand:\n{ir}");
    assert!(call_count(&ir) >= 1, "the structural hash is a runtime call:\n{ir}");
}

#[test]
fn generic_hash_has_no_result_box_fallback() {
    let ir = entry_ir_std(
        "module M\npublic hash : 'a -> Int\nlet hash value = Prim.hash value\n",
        "hash",
    );
    assert_eq!(call_count(&ir), 1, "only the boxed-operand hash fallback calls the runtime:\n{ir}");
    assert_eq!(ir.matches("brif").count(), 1, "only the operand needs a tag guard:\n{ir}");
}

#[test]
fn generic_hash_keeps_uniform_first_class_results() {
    let source = "module M\npublic hash : 'a -> Int\nlet hash value = Prim.hash value\npublic main : Runtime -> Unit / { Console }\nlet main r =\n  let values = [0, -1, 9223372036854775807, -9223372036854775808]\n  let hashes = List.map hash values\n  let expected = List.map (fun value -> Prim.hash value) values\n  let boxed = hash (7, \"value\") = Prim.hash (7, \"value\")\n  let nested = hash (Some (Some 7)) = Prim.hash (Some (Some 7))\n  r.console.writeLine (if hashes = expected && boxed && nested then \"yes\" else \"no\")\n";
    assert_eq!(run_std(source), (0, "yes\n".into()));
}

#[test]
fn niche_b_option_references_the_none_sentinel_symbol_not_a_call() {
    // A niche Scheme-B `Option Int` tests `v != None` (the match) and builds `None`
    // from the sentinel's relocatable address — a `symbol_value`, not a
    // `fai_none_value` runtime call. `fai_none_value` is the only nullary runtime
    // function such code could call, so its `() -> i64` call signature must be
    // absent and the sentinel symbol must be referenced.
    let src = indoc! {r#"
        module M

        g : Option Int -> Option Int
        let g o =
          match o with
          | None -> None
          | Some x -> Some (x + 1)
    "#};
    let ir = entry_ir(src, "g");
    assert!(ir.contains("symbol_value"), "references the None sentinel symbol:\n{ir}");
    assert!(
        !ir.contains("() -> i64"),
        "the niche None is a symbol address, not a fai_none_value call:\n{ir}"
    );
}
