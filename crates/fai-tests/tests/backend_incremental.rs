//! Incremental-vs-clean verification for the backend queries.
//!
//! Replays a sequence of workspace edits against one long-lived (incremental)
//! database and, at each revision, against a fresh database, asserting that the
//! lowered IR, the reference-counted IR, and the emitted object code all match.
//! A stale cache would diverge from the clean build, so this guards the
//! correctness of `core`/`rc`/`object_code` invalidation (object code must be
//! deterministic for this to hold).

use fai_core::{core, helper_inlined, pretty_def};
use fai_db::Db;
use fai_driver::object_code;
use fai_rc::rc;
use fai_syntax::Symbol;
use fai_tests::{Revision, assert_incremental_matches_clean};
use indoc::indoc;

#[test]
fn adding_and_changing_a_global_read_matches_clean_objects() {
    let float = "module Values\npublic offset : Float\nlet offset = 1.5\n";
    let integer = "module Values\npublic offset : Int\nlet offset = 2\n";
    let literal = "module Caller\npublic add : Float -> Float\nlet add x = x + 1.0\n";
    let read = "module Caller\npublic add : Float -> Float\nlet add x = x + Values.offset\n";
    let convert =
        "module Caller\npublic add : Float -> Float\nlet add x = x + Int.toFloat Values.offset\n";
    fai_tests::assert_incremental_with_std_matches_clean(
        &[
            &[("Values.fai", float), ("Caller.fai", literal)],
            &[("Values.fai", float), ("Caller.fai", read)],
            &[("Values.fai", integer), ("Caller.fai", convert)],
            &[("Values.fai", float), ("Caller.fai", read)],
        ],
        |db, files| {
            (*object_code(db, db.source_file(files[1]).unwrap(), Symbol::intern("add"), false))
                .clone()
        },
    );
}

#[test]
fn captured_local_function_edits_match_clean_native_objects() {
    let source = "module M\nlet make k =\n  let add x = k + x\n  fun n -> add n\n";
    let explicit = source.replace("add x =", "add = fun x ->");
    let predicate = source.replace("k + x", "k < x");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &explicit)], &[("M.fai", &predicate)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("make"), false))
                .clone()
        },
    );
}

#[test]
fn comments_preserve_captured_local_function_lowering() {
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let source = "module M\nlet make k =\n  let add x = k + x\n  fun n -> add n\n";
    let id = db.add_source("M.fai".into(), source.into());
    let file = db.source_file(id).unwrap();
    let name = Symbol::intern("make");
    let ir = core(&db, file, name);
    let before = object_code(&db, file, name, false);
    db.add_source("M.fai".into(), format!("// unchanged binding\n{source}"));
    assert_eq!(ir, core(&db, file, name));
    let after = object_code(&db, file, name, false);
    assert!(std::sync::Arc::ptr_eq(&before, &after));
}

#[test]
fn array_layout_preservation_edits_match_clean_objects() {
    let source = "module M\nlet copy n source target = if n <= 0 then target else copy (n - 1) source (Array.unsafeSet (n - 1) (Array.unsafeGet (n - 1) source) target)\n";
    let edited = source.replace("source (Array.unsafeSet", "target (Array.unsafeSet");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)], &[("M.fai", source)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("copy"), false))
                .clone()
        },
    );
}

#[test]
fn scalar_tail_choice_edits_match_clean_native_objects() {
    let source = "module M\nlet loop n total = if n <= 0 then total else if n % 2 = 0 then loop (n - 1) (total + 1) else loop (n - 1) (total - 1)\n";
    let edited = source.replace("total - 1", "total / n");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)], &[("M.fai", source)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("loop"), false))
                .clone()
        },
    );
}

#[test]
fn synthesized_wrapper_edits_match_clean_loops() {
    let plus = "module A\npublic combine : Int -> Int -> Int\nlet combine a b = a + b\n";
    let minus = plus.replace("a + b", "b - a");
    let caller = "module B\nlet total xs = Array.foldl A.combine 0 xs\n";
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("A.fai", plus), ("B.fai", caller)], &[("A.fai", &minus), ("B.fai", caller)]],
        |db, files| {
            (*fai_core::fuse_def(db, db.source_file(files[1]).unwrap(), Symbol::intern("total")))
                .clone()
        },
    );
}

#[test]
fn nonwrapper_body_edits_keep_the_generated_caller_firewall() {
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let source = "module A\npublic combine : Int -> Int -> Int\nlet combine a b = a + b + 1\n";
    db.add_source("A.fai".into(), source.into());
    let id = db
        .add_source("B.fai".into(), "module B\nlet total xs = Array.foldl A.combine 0 xs\n".into());
    let file = db.source_file(id).unwrap();
    let before = fai_core::fuse_def(&db, file, Symbol::intern("total"));
    db.add_source("A.fai".into(), source.replace("+ 1", "+ 2"));
    let after = fai_core::fuse_def(&db, file, Symbol::intern("total"));
    assert!(std::sync::Arc::ptr_eq(&before, &after));
}

#[test]
fn demanded_result_helper_edits_match_clean_native_objects() {
    let source = "module M\nlet step n = if n <= 0 then Some (n, 42) else step (n - 1)\nlet unpack n = match step n with | None -> 0 | Some (left, right) -> left + right\n";
    let edited = source.replace("42", "43");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("unpack"), false))
                .clone()
        },
    );
}

#[test]
fn demanded_result_comment_edits_cut_off_native_recomputation() {
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let source = "module M\nlet step n = if n <= 0 then Some (n, 42) else step (n - 1)\nlet unpack n = match step n with | None -> 0 | Some (left, right) -> left + right\n";
    let id = db.add_source("M.fai".into(), source.into());
    let file = db.source_file(id).unwrap();
    let before = object_code(&db, file, Symbol::intern("unpack"), false);
    db.add_source("M.fai".into(), format!("// new location\n{source}"));
    let after = object_code(&db, file, Symbol::intern("unpack"), false);
    assert!(std::sync::Arc::ptr_eq(&before, &after));
}

#[test]
fn demanded_result_helpers_keep_the_cross_file_body_firewall() {
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let source = "module A\npublic step : Int -> Option (Int * Int)\nlet step n = if n <= 0 then Some (n, 42) else step (n - 1)\n";
    db.add_source("A.fai".into(), source.into());
    let caller = db.add_source("B.fai".into(), "module B\nlet unpack n = match A.step n with | None -> 0 | Some (left, right) -> left + right\n".into());
    let file = db.source_file(caller).unwrap();
    let before = object_code(&db, file, Symbol::intern("unpack"), false);
    db.add_source("A.fai".into(), source.replace("42", "43"));
    let after = object_code(&db, file, Symbol::intern("unpack"), false);
    assert!(std::sync::Arc::ptr_eq(&before, &after));
}

const MAIN_A: &str = indoc! {r#"
    module Main

    public main : Runtime -> Unit / { Console }
    let main r = r.console.writeLine (Int.toString (Helper.helper 41))
"#};
const MAIN_B: &str = indoc! {r#"
    module Main

    public main : Runtime -> Unit / { Console }
    let main r = r.console.writeLine (Int.toString (Helper.helper 7))
"#};
const HELPER_1: &str = indoc! {r#"
    module Helper

    public helper : Int -> Int
    let helper x = x + 1
"#};
const HELPER_2: &str = indoc! {r#"
    module Helper

    public helper : Int -> Int
    let helper x = x + 2
"#};
const HELPER_COMMENT: &str = indoc! {r#"
    module Helper

    // shift byte offsets without changing the item tree
    public helper : Int -> Int
    let helper x = x + 2
"#};

#[test]
fn backend_queries_are_incrementally_correct() {
    let r0: &[(&str, &str)] = &[("Main.fai", MAIN_A), ("Helper.fai", HELPER_1)];
    let r1: &[(&str, &str)] = &[("Main.fai", MAIN_A), ("Helper.fai", HELPER_2)];
    let r2: &[(&str, &str)] = &[("Main.fai", MAIN_B), ("Helper.fai", HELPER_2)];
    let r3: &[(&str, &str)] = &[("Main.fai", MAIN_B), ("Helper.fai", HELPER_COMMENT)];
    let r4: &[(&str, &str)] = &[("Main.fai", MAIN_A), ("Helper.fai", HELPER_1)];
    let revisions: &[Revision] = &[r0, r1, r2, r3, r4];

    assert_incremental_matches_clean(revisions, |db, ids| {
        let main = db.source_file(ids[0]).unwrap();
        let helper = db.source_file(ids[1]).unwrap();
        let (m, h) = (Symbol::intern("main"), Symbol::intern("helper"));
        (
            (*object_code(db, main, m, false)).clone(),
            (*object_code(db, helper, h, false)).clone(),
            pretty_def(&core(db, main, m)),
            pretty_def(&rc(db, helper, h)),
        )
    });
}

// An intra-module helper (`mk`) folded into its caller (`top`). Editing `mk`'s body
// must invalidate the inlined `top` correctly: from-scratch and incremental builds
// must agree on the folded Core, the reference-counted IR, and the object code.
const LIB_MK1: &str = indoc! {r#"
    module Lib

    mk : Int -> Int
    let mk x = x + x

    public top : Int -> Int
    let top x = mk x + 1
"#};
const LIB_MK2: &str = indoc! {r#"
    module Lib

    mk : Int -> Int
    let mk x = x + x + x

    public top : Int -> Int
    let top x = mk x + 1
"#};
const LIB_MK_COMMENT: &str = indoc! {r#"
    module Lib

    // shift byte offsets without changing the folded body
    mk : Int -> Int
    let mk x = x + x + x

    public top : Int -> Int
    let top x = mk x + 1
"#};

#[test]
fn inlined_helper_is_incrementally_correct() {
    let r0: &[(&str, &str)] = &[("Lib.fai", LIB_MK1)];
    let r1: &[(&str, &str)] = &[("Lib.fai", LIB_MK2)];
    let r2: &[(&str, &str)] = &[("Lib.fai", LIB_MK_COMMENT)];
    let r3: &[(&str, &str)] = &[("Lib.fai", LIB_MK1)];
    let revisions: &[Revision] = &[r0, r1, r2, r3];

    assert_incremental_matches_clean(revisions, |db, ids| {
        let lib = db.source_file(ids[0]).unwrap();
        let (top, mk) = (Symbol::intern("top"), Symbol::intern("mk"));
        (
            (*object_code(db, lib, top, false)).clone(),
            pretty_def(&helper_inlined(db, lib, top)),
            pretty_def(&rc(db, lib, top)),
            pretty_def(&helper_inlined(db, lib, mk)),
        )
    });
}

#[test]
fn data_layout_changes_match_clean_native_objects() {
    let small = "module M\npublic type T = | End | C Int\npublic head : T -> Int\nlet head value = match value with | End -> 0 | C x -> x\n";
    let wide = "module M\npublic type T = | End | C Int Float Float Float Float Float Float Float Float Float\npublic head : T -> Int\nlet head value = match value with | End -> 0 | C x _ _ _ _ _ _ _ _ _ -> x\n";
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", small)], &[("M.fai", wide)], &[("M.fai", small)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let name = Symbol::intern("head");
            ((*rc(db, file, name)).clone(), (*object_code(db, file, name, false)).clone())
        },
    );
}

#[test]
fn constructor_allocation_domain_edits_match_clean_native_objects() {
    let boxed = "module M\ntype T = | A Int | B Int\nlet kind value = match value with | A _ -> 3 | B _ -> 7\n";
    let mixed = boxed.replace("| A Int", "| A").replace("| A _", "| A");
    let comment = format!("// same allocation domain\n{boxed}");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", boxed)], &[("M.fai", &mixed)], &[("M.fai", &comment)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let name = Symbol::intern("kind");
            ((*rc(db, file, name)).clone(), (*object_code(db, file, name, false)).clone())
        },
    );
}

#[test]
fn constructor_domain_keeps_comment_edit_cutoff() {
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let source = "module M\ntype T = | A Int | B Int\nlet kind value = match value with | A _ -> 3 | B _ -> 7\n";
    let id = db.add_source("M.fai".into(), source.into());
    let file = db.source_file(id).unwrap();
    let name = Symbol::intern("kind");
    let before = object_code(&db, file, name, false);
    db.add_source("M.fai".into(), format!("// shifted source\n{source}"));
    let after = object_code(&db, file, name, false);
    assert!(std::sync::Arc::ptr_eq(&before, &after));
}

#[test]
fn borrowed_array_length_edits_match_clean_native_objects() {
    let borrowed = "module M\nlet size values = Array.length values\n";
    let owned = "module M\nlet size values = Array.length (Array.push 1 values)\n";
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", borrowed)], &[("M.fai", owned)], &[("M.fai", borrowed)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("size"), false))
                .clone()
        },
    );
}

#[test]
fn array_element_release_class_edits_match_clean_native_objects() {
    let leaf =
        "module M\nlet size n =\n  let values = Array.repeat n false\n  Array.length values\n";
    let counted = leaf.replace("false", "9223372036854775807");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", leaf)], &[("M.fai", &counted)], &[("M.fai", leaf)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("size"), false))
                .clone()
        },
    );
}

#[test]
fn reserved_builder_edits_match_clean_generated_functions() {
    let counted = "module M\nlet build n = Array.range 0 n\n";
    let uncounted = "module M\nlet build n = Array.fromList (List.range 0 n)\n";
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", counted)], &[("M.fai", uncounted)], &[("M.fai", counted)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let name = Symbol::intern("build");
            (
                (*fai_core::fuse_def(db, file, name)).clone(),
                (*object_code(db, file, name, false)).clone(),
            )
        },
    );
}

#[test]
fn bulk_repeat_bound_edits_match_clean_native_objects() {
    let safe = "module M\nlet first n =\n  let values = Array.repeat n 7\n  if n > 0 then Array.unsafeGet 0 values else 0\n";
    let checked = safe.replace("n > 0", "n >= 0");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", safe)], &[("M.fai", &checked)], &[("M.fai", safe)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("first"), false))
                .clone()
        },
    );
}

#[test]
fn literal_string_loop_eligibility_edits_match_clean_native_objects() {
    let literal =
        "module M\nlet build n text = if n <= 0 then text else build (n - 1) (text ++ \"ab\")\n";
    let computed = literal.replace("\"ab\"", "Int.toString n");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", literal)], &[("M.fai", &computed)], &[("M.fai", literal)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("build"), false))
                .clone()
        },
    );
}

#[test]
fn string_startup_reentry_edits_match_clean_native_objects() {
    let source = "module M\nlet build n text = if n <= 0 then text else if n % 2 = 0 then build (n - 1) (text ++ \"a\") else build (n - 1) (text ++ \"b\")\n";
    let edited = source.replace("(text ++ \"b\")", "text");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)], &[("M.fai", source)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("build"), false))
                .clone()
        },
    );
}

#[test]
fn unrelated_body_edits_preserve_data_layout_cutoff() {
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let a =
        "module A\npublic type T = | End | C Int\npublic other : Int -> Int\nlet other x = x + 1\n";
    db.add_source("A.fai".into(), a.into());
    let b = db.add_source("B.fai".into(), "module B\npublic head : A.T -> Int\nlet head value = match value with | A.End -> 0 | A.C x -> x\n".into());
    let file = db.source_file(b).unwrap();
    let name = Symbol::intern("head");
    let before = rc(&db, file, name);
    db.add_source("A.fai".into(), a.replace("x + 1", "x + 2"));
    let after = rc(&db, file, name);
    assert!(
        std::sync::Arc::ptr_eq(&before, &after),
        "a body edit leaves the consumer's typed layout query cached"
    );
}

#[test]
fn recursive_scalar_body_edits_match_clean_native_objects() {
    let source = "module M\nlet f n = if n <= 1 then n else f (n - 1) + f (n - 2)\n";
    let edited = source.replace("then n", "then n + 1");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            (*object_code(db, file, Symbol::intern("f"), false)).clone()
        },
    );
}

#[test]
fn scalar_list_scan_edits_match_clean_native_objects() {
    let source = "module M\nlet scan acc xs = match xs with | [] -> acc | x :: rest -> scan (acc + x) rest\n";
    let edited = source.replace("acc + x", "acc - x");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("scan"), false))
                .clone()
        },
    );
}

#[test]
fn addition_tail_recursion_edits_match_clean_native_objects() {
    let source = "module M\nlet sum n = if n <= 0 then 0 else n + sum (n - 1)\n";
    let edited = source.replace("n + sum", "(n * 2) + sum");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("sum"), false))
                .clone()
        },
    );
}

#[test]
fn resource_free_search_edits_match_clean_native_objects() {
    let source = "module M\ntype T = | End | Node Int T\nlet scan tree = match tree with | End -> true | Node _ rest -> scan rest\n";
    let resource = source.replace("Node Int T", "Node Reader T");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &resource)], &[("M.fai", source)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let name = Symbol::intern("scan");
            ((*rc(db, file, name)).clone(), (*object_code(db, file, name, false)).clone())
        },
    );
}

#[test]
fn unrelated_body_edits_preserve_search_cutoff() {
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let a = "module A\npublic type T = | End | Node Int T\npublic other : Int -> Int\nlet other x = x + 1\n";
    db.add_source("A.fai".into(), a.into());
    let b = db.add_source("B.fai".into(), "module B\npublic scan : A.T -> Bool\nlet scan tree = match tree with | A.End -> true | A.Node _ rest -> scan rest\n".into());
    let file = db.source_file(b).unwrap();
    let name = Symbol::intern("scan");
    let before = object_code(&db, file, name, false);
    db.add_source("A.fai".into(), a.replace("x + 1", "x + 2"));
    let after = object_code(&db, file, name, false);
    assert!(
        std::sync::Arc::ptr_eq(&before, &after),
        "unrelated bodies do not invalidate the data-search object"
    );
}

#[test]
fn polymorphic_borrow_changes_update_callers_incrementally() {
    let borrowed = "module A\npublic same : 'a -> 'a -> Bool\nlet same a b = a = b\n";
    let owned = "module A\npublic same : 'a -> 'a -> Bool\nlet same a b = (a, b) = (a, b)\n";
    let caller = "module B\npublic same : String -> String -> Bool\nlet same a b = A.same a b\n";
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("A.fai", borrowed), ("B.fai", caller)], &[("A.fai", owned), ("B.fai", caller)]],
        |db, files| {
            let name = Symbol::intern("same");
            let file = db.source_file(files[1]).unwrap();
            ((*rc(db, file, name)).clone(), (*object_code(db, file, name, false)).clone())
        },
    );
}

#[test]
fn callback_invariance_edits_match_clean_native_objects() {
    let invariant = "module M\nlet loop f g n x = if n <= 0 then x else loop f g (n - 1) (f x)\n";
    let changing = invariant.replace("loop f g (n - 1)", "loop g f (n - 1)");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", invariant)], &[("M.fai", &changing)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            (*object_code(db, file, Symbol::intern("loop"), false)).clone()
        },
    );
}

#[test]
fn uniform_leaf_eligibility_edits_match_clean_native_objects() {
    let source = "module M\nlet make u = fun a b -> a - b\n";
    let edited = source.replace("a - b", "(a - b) + 1");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("make"), false))
                .clone()
        },
    );
}

#[test]
fn discarded_field_edits_match_clean_native_objects() {
    let source = "module M\ntype Slot 'a 'b = | Full 'a 'b\nlet probe i xs = match Array.unsafeGet i xs with | Full k v -> (k, xs)\n";
    let edited = source.replace("(k, xs)", "(v, xs)");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let name = Symbol::intern("probe");
            ((*rc(db, file, name)).clone(), (*object_code(db, file, name, false)).clone())
        },
    );
}

#[test]
fn unique_constructor_tag_edits_match_clean_native_objects() {
    let source = "module M\ntype T = | Empty | Full Int\nlet kind value = match value with | Empty -> 0 | _ -> 1\n";
    let edited = source.replace("Full Int", "Full Int | Other Bool");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)], &[("M.fai", source)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let name = Symbol::intern("kind");
            ((*rc(db, file, name)).clone(), (*object_code(db, file, name, false)).clone())
        },
    );
}

#[test]
fn borrowed_field_lifetime_edits_match_clean_native_objects() {
    let source = "module M\ntype Slot 'a = | Full 'a String\nlet probe key i xs = match Array.unsafeGet i xs with | Full stored _ -> if stored = key then Array.length xs else 0\n";
    let edited = source.replace("if stored = key then Array.length xs else 0", "(stored, xs)");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let name = Symbol::intern("probe");
            ((*rc(db, file, name)).clone(), (*object_code(db, file, name, false)).clone())
        },
    );
}

#[test]
fn spread_self_tail_edits_match_clean_native_objects() {
    let source = "module M\ntype State = { value : Float }\nlet loop n state = if n <= 0 then state else loop (n - 1) { value = state.value + 1.0 }\n";
    let edited = source.replace(
        "else loop (n - 1) { value = state.value + 1.0 }",
        "else\n  let prior = loop (n - 1) state\n  { value = prior.value + 1.0 }",
    );
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("loop"), false))
                .clone()
        },
    );
}

#[test]
fn canonical_callback_shape_edits_match_clean_native_objects() {
    let source = "module M\nlet make _ = fun a b -> a - b\n";
    let edited = source.replace("a - b", "b - a");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("make"), false))
                .clone()
        },
    );
}

#[test]
fn numeric_array_loop_eligibility_edits_match_clean_native_objects() {
    let source =
        "module M\nlet loop n xs = if n <= 0 then xs else loop (n - 1) (Array.unsafeSet 0 n xs)\n";
    let edited = source.replace("Array.unsafeSet 0 n xs", "Array.push n xs");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("loop"), false))
                .clone()
        },
    );
}

#[test]
fn checked_access_order_edits_update_callee_facts() {
    let source = "module M\nlet probe depth i xs = if depth <= 0 then Array.unsafeGet i xs else probe (depth - 1) i xs\npublic read : Int -> Array Int -> Int\nlet read i xs =\n  let first = Array.unsafeGet i xs\n  first + probe 0 i xs\n";
    let edited = source.replace(
        "let first = Array.unsafeGet i xs\n  first + probe 0 i xs",
        "let first = probe 0 i xs\n  first + Array.unsafeGet i xs",
    );
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let name = Symbol::intern("probe");
            (fai_rc::entry_bounds(db, file, name), (*object_code(db, file, name, false)).clone())
        },
    );
}

#[test]
fn borrowed_list_scan_edits_update_the_callers_ownership() {
    let source = "module A\npublic sum : Int -> List Int -> Int\nlet sum acc xs = match xs with | [] -> acc | x :: rest -> sum (acc + x) rest\n";
    let changed = source
        .replace("sum (acc + x) rest", "if x < 0 then sum acc (0 :: rest) else sum (acc + x) rest");
    let caller = "module B\npublic run : List Int -> Int\nlet run xs = A.sum 0 xs + A.sum 0 xs\n";
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("A.fai", source), ("B.fai", caller)], &[("A.fai", &changed), ("B.fai", caller)]],
        |db, files| {
            let file = db.source_file(files[1]).unwrap();
            let name = Symbol::intern("run");
            ((*rc(db, file, name)).clone(), (*object_code(db, file, name, false)).clone())
        },
    );
}

#[test]
fn float_literal_sign_edits_match_clean_native_objects() {
    let source = "module M\nlet below x = x < 4.0\n";
    let edited = source.replace("4.0", "-4.0");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("below"), false))
                .clone()
        },
    );
}

#[test]
fn fixed_point_counter_dependence_edits_match_clean_native_objects() {
    let source = "module M\nlet loop i n x = if i >= n then x else loop (i + 1) n (x * 0.5)\n";
    let edited = source.replace("x * 0.5", "x + Int.toFloat i");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("loop"), false))
                .clone()
        },
    );
}

#[test]
fn generic_option_scheme_edits_update_callers_incrementally() {
    let generic = "module A\npublic forward : Option 'a -> Option 'a\nlet forward x = x\n";
    let concrete = "module A\npublic forward : Option String -> Option String\nlet forward x = x\n";
    let caller =
        "module B\npublic forward : Option String -> Option String\nlet forward x = A.forward x\n";
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("A.fai", generic), ("B.fai", caller)], &[("A.fai", concrete), ("B.fai", caller)]],
        |db, files| {
            (*object_code(db, db.source_file(files[1]).unwrap(), Symbol::intern("forward"), false))
                .clone()
        },
    );
}

#[test]
fn integer_box_sharing_edits_match_clean_native_objects() {
    let source = "module M\npublic pair : Int -> (Int * Int)\nlet pair x = (x + 1, x + 1)\n";
    let edited = source.replace("(x + 1, x + 1)", "(x + 1, x + 2)");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("pair"), false))
                .clone()
        },
    );
}

#[test]
fn scalar_specialization_edits_match_clean_generated_functions() {
    let source = "module M\nlet descend level n = if level = 0 then n else descend (level - 1) (n + 1)\nlet run n = descend 3 n\n";
    let edited = source.replace("n + 1", "n + 2");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let name = Symbol::intern("run");
            (
                (*fai_core::fuse_def(db, file, name)).clone(),
                (*object_code(db, file, name, false)).clone(),
            )
        },
    );
}

#[test]
fn repeated_map_callback_edits_match_clean_synthesized_workers() {
    let source = "module M\nlet step x = x * 0.5\nlet loop i n xs = if i >= n then xs else loop (i + 1) n (Array.map step xs)\n";
    let edited = source.replace("x * 0.5", "x * 0.25");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let name = Symbol::intern("loop");
            (
                (*fai_core::fuse_def(db, file, name)).clone(),
                (*object_code(db, file, name, false)).clone(),
            )
        },
    );
}

#[test]
fn dying_field_lifetime_edits_match_clean_native_objects() {
    let source = "module M\npublic swap : (String * String) -> (String * String)\nlet swap pair = match pair with | (a, b) -> (b, a)\n";
    let edited = source.replace("(b, a)", "if a = b then pair else (b, a)");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("swap"), false))
                .clone()
        },
    );
}

#[test]
fn alternative_field_lifetimes_match_clean_native_objects() {
    let source = "module M\ntype Choice = | A String String | B String String\nlet swap pair = match pair with | A a b -> A b a | B a b -> B b a\n";
    let edited = source.replace("B b a", "if a = b then pair else B b a");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)], &[("M.fai", source)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("swap"), false))
                .clone()
        },
    );
}

#[test]
fn integer_tagging_range_edits_match_clean_native_objects() {
    let source = "module M\nlet append n values = if n < 0 then values else if n < Array.length values then Array.push n values else values\n";
    let edited = source.replace("n < Array.length values", "n >= Array.length values");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)], &[("M.fai", source)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("append"), false))
                .clone()
        },
    );
}

#[test]
fn integer_state_return_abi_edits_match_clean_callers() {
    let split = "module A\npublic make : Int -> (Int * Array Int)\nlet make value = (value, Array.singleton value)\n";
    let boxed = "module A\npublic make : Int -> (Int * Int)\nlet make value = (value, value)\n";
    let caller = "module B\npublic run : Int -> Int\nlet run value = match A.make value with | (number, _) -> number\n";
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("A.fai", split), ("B.fai", caller)], &[("A.fai", boxed), ("B.fai", caller)]],
        |db, files| {
            (*object_code(db, db.source_file(files[1]).unwrap(), Symbol::intern("run"), false))
                .clone()
        },
    );
}

#[test]
fn local_constructor_branch_edits_match_clean_lowering() {
    let source = "module M\nlet choose yes = if yes then Some (1, 2) else None\npublic run : Bool -> Int\nlet run yes = match choose yes with | Some (a, b) -> a + b | None -> 0\n";
    let edited = source.replace("Some (1, 2)", "Some (3, 4)");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let name = Symbol::intern("run");
            (
                (*fai_core::fuse_def(db, file, name)).clone(),
                (*object_code(db, file, name, false)).clone(),
            )
        },
    );
}

#[test]
fn affine_counter_edits_match_clean_native_predicates() {
    let source = "module M\nlet scan fixed distance xs = match xs with | [] -> true | x :: rest -> if x - fixed = distance then false else scan fixed (distance + 1) rest\n";
    let changed_step = source.replace("distance + 1", "distance - 7");
    let changed_invariant =
        source.replace("scan fixed (distance + 1)", "scan (fixed + 1) (distance + 1)");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &changed_step)], &[("M.fai", &changed_invariant)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("scan"), false))
                .clone()
        },
    );
}

#[test]
fn descending_fixed_point_edits_match_clean_native_objects() {
    let source = "module M\nlet loop n x = if n <= 0 then x else loop (n - 1) (x * 0.5)\n";
    let edited = source.replace("x * 0.5", "x + Int.toFloat n");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("loop"), false))
                .clone()
        },
    );
}

#[test]
fn nonnegative_division_guard_edits_match_clean_native_objects() {
    let source = "module M\npublic halve : Int -> Int -> Int\nlet halve value count = if value <= 0 then count else halve (value / 2) (count + 1)\n";
    let edited = source.replace("value <= 0", "value = 0");
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", source)], &[("M.fai", &edited)]],
        |db, files| {
            (*object_code(db, db.source_file(files[0]).unwrap(), Symbol::intern("halve"), false))
                .clone()
        },
    );
}

#[test]
fn bounded_literal_producer_edits_match_clean_fold_lowering() {
    let items = (1..=16).map(|n| format!("n + {n}")).collect::<Vec<_>>().join(", ");
    let source = format!(
        "module M\nlet items n = [{items}]\nlet divide acc item = acc / item\npublic run : Int -> Int\nlet run n = List.foldl divide 100 (items n)\n"
    );
    let edited = source.replacen("n + 1,", "n + 2,", 1);
    fai_tests::assert_incremental_with_std_matches_clean(
        &[&[("M.fai", &source)], &[("M.fai", &edited)]],
        |db, files| {
            let file = db.source_file(files[0]).unwrap();
            let name = Symbol::intern("run");
            (
                (*fai_core::fuse_def(db, file, name)).clone(),
                (*object_code(db, file, name, false)).clone(),
            )
        },
    );
}

#[test]
fn rejected_literal_producer_edits_stop_at_the_eligibility_query() {
    let mut db = fai_db::FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let items = (1..=17).map(|n| format!("n + {n}")).collect::<Vec<_>>().join(", ");
    let source = format!(
        "module M\nlet items n = [{items}]\nlet divide acc item = acc / item\npublic run : Int -> Int\nlet run n = List.foldl divide 100 (items n)\n"
    );
    let id = db.add_source("M.fai".into(), source.clone());
    let file = db.source_file(id).unwrap();
    let name = Symbol::intern("run");
    let before = fai_core::fuse_def(&db, file, name);
    db.add_source("M.fai".into(), source.replacen("n + 1,", "n + 2,", 1));
    let after = fai_core::fuse_def(&db, file, name);
    assert!(
        std::sync::Arc::ptr_eq(&before, &after),
        "a rejected producer body must not invalidate its consumer"
    );
}
