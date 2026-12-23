//! Tests for precise reference-count insertion.
//!
//! The primary guard is the abstract reference-count interpreter
//! ([`crate::check_rc`]): it walks each reference-counted function on every path,
//! modeling ownership (owned-live / consumed / dropped), borrowing (projection
//! bases and offset evidence read without consuming), and captures (borrowed,
//! never dropped). It checks that every owned binding is consumed-or-dropped
//! exactly once per path, that no value is used after release or dropped twice,
//! that captures are never dropped, and that branches leave a consistent state.
//! Snapshot tests pin the exact dup/drop shapes for representative programs.

use fai_core::ir::LoweredDef;
use fai_core::pretty_def;
use fai_db::{Db, FaiDatabase, SourceFile};
use fai_resolve::DefId;
use fai_syntax::Symbol;
use indoc::indoc;

use crate::rc;

pub(crate) fn db_with(src: &str) -> (FaiDatabase, SourceFile) {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("M.fai".into(), src.to_owned());
    let file = db.source_file(id).unwrap();
    (db, file)
}

pub(crate) fn rc_of(src: &str, name: &str) -> String {
    let (db, file) = db_with(src);
    let sym = Symbol::intern(name);
    let def = rc(&db, file, sym);
    if fai_test_cases::enabled() {
        assert_well_typed(&db, file).unwrap();
        check_sound(&db, &def).unwrap();
        let wire = wire_definition(&db, &def);
        fai_test_cases::program("ownershipGraph", src, name, (&wire.entry_borrowed, &wire.fns));
    }
    pretty_def(&def)
}

fn wire_definition(db: &dyn Db, def: &LoweredDef) -> fai_core::wire::WireDef {
    fai_core::wire::def_to_wire(
        def,
        &|id| {
            let source = db.source_file(id.file).unwrap();
            fai_resolve::module_name(db, source).unwrap().0.as_str().to_owned()
        },
        def.entry().params.len(),
        (*fai_core::abi_of(db, def.def)).clone(),
        Vec::new(),
        Default::default(),
        Default::default(),
    )
}

/// Reference-counts `name` in `src` and checks soundness, returning the first
/// violation (if any). The one-shot form the generators drive. Rejects programs
/// that do not typecheck, so soundness is never asserted vacuously over `Error`
/// nodes.
pub(crate) fn check_program(src: &str, name: &str) -> Result<(), String> {
    let (db, file) = db_with(src);
    assert_well_typed(&db, file)?;
    let def = rc(&db, file, Symbol::intern(name));
    check_sound(&db, &def)?;
    fai_test_cases::program("ownership", src, name, ());
    Ok(())
}

/// The inferred borrow signature of `name` in `src` (per-parameter: borrowed vs
/// owned). Asserts the program typechecks first.
pub(crate) fn borrow_sig(src: &str, name: &str) -> Vec<bool> {
    let (db, file) = db_with(src);
    assert_well_typed(&db, file).unwrap_or_else(|e| panic!("`{name}` {e}\n{src}"));
    let mask = crate::borrow_signature(&db, file, Symbol::intern(name)).0;
    fai_test_cases::value("borrow", src, name, mask)
}

/// The inferred escape signature of `name` in `src` (per-parameter: escapes its
/// activation vs. confined to it). Asserts the program typechecks first.
pub(crate) fn escape_sig(src: &str, name: &str) -> Vec<bool> {
    let (db, file) = db_with(src);
    assert_well_typed(&db, file).unwrap_or_else(|e| panic!("`{name}` {e}\n{src}"));
    let escapes = crate::escape_signature(&db, file, Symbol::intern(name)).0;
    fai_test_cases::value("escape", src, name, escapes)
}

/// The inferred length-preservation pairs of `name` in `src` (sorted
/// `(result-component, parameter)` pairs). Asserts the program typechecks first.
pub(crate) fn lenpres_sig(src: &str, name: &str) -> Vec<(u32, u32)> {
    let (db, file) = db_with(src);
    assert_well_typed(&db, file).unwrap_or_else(|e| panic!("`{name}` {e}\n{src}"));
    let pairs = crate::length_preservation(&db, file, Symbol::intern(name)).0;
    fai_test_cases::value("lengths", src, name, pairs)
}

/// The inferred entry-fact difference edges of `name` in `src`. Asserts the program
/// typechecks first.
pub(crate) fn entry_edges(src: &str, name: &str) -> Vec<(fai_core::PTerm, fai_core::PTerm, i64)> {
    let (db, file) = db_with(src);
    assert_well_typed(&db, file).unwrap_or_else(|e| panic!("`{name}` {e}\n{src}"));
    crate::entry_bounds(&db, file, Symbol::intern(name)).edges.clone()
}

/// The inferred result-fact difference edges of `name` in `src`. Asserts the program
/// typechecks first.
pub(crate) fn result_edges(src: &str, name: &str) -> Vec<(fai_core::RTerm, fai_core::RTerm, i64)> {
    let (db, file) = db_with(src);
    assert_well_typed(&db, file).unwrap_or_else(|e| panic!("`{name}` {e}\n{src}"));
    crate::result_facts(&db, file, Symbol::intern(name)).edges.clone()
}

/// Whether calling `name` in `src` is pure and total. Asserts the program
/// typechecks first.
pub(crate) fn pure_total(src: &str, name: &str) -> bool {
    let (db, file) = db_with(src);
    assert_well_typed(&db, file).unwrap_or_else(|e| panic!("`{name}` {e}\n{src}"));
    let total = crate::purity::is_pure_total(&db, file, Symbol::intern(name));
    fai_test_cases::value("total", src, name, total)
}

/// The flattenable mutual-tail-recursion groups in `src`, as member-name lists.
pub(crate) fn mutual_member_groups(src: &str) -> Vec<Vec<String>> {
    let (db, file) = db_with(src);
    assert_well_typed(&db, file).unwrap_or_else(|e| panic!("{e}\n{src}"));
    let groups = crate::mutual_groups(&db, file)
        .groups
        .iter()
        .map(|g| g.members.iter().map(|m| m.name.as_str().to_owned()).collect())
        .collect();
    fai_test_cases::value("mutualGroups", src, "", groups)
}

/// For the group containing `member` in `src`, whether the combined function is
/// reference-count sound and was flattened into a loop, and whether each member's
/// wrapper is sound.
pub(crate) fn mutual_combined(src: &str, member: &str) -> (bool, bool, bool) {
    let (db, file) = db_with(src);
    assert_well_typed(&db, file).unwrap_or_else(|e| panic!("{e}\n{src}"));
    let groups = crate::mutual_groups(&db, file);
    let id = DefId::new(file.source(&db), Symbol::intern(member));
    let group = groups.group_of(id).expect("member belongs to a flattenable group");

    let combined = crate::combined_lowered(&db, file, group);
    let rc = crate::rc_lowered(&db, &combined, &crate::BorrowSig(vec![false; group.arity]));
    let sound = check_sound(&db, &rc).is_ok();
    let flattened = pretty_def(&rc).contains("(join ");

    let wrappers_sound = group.members.iter().all(|&m| {
        let w = crate::member_wrapper(&db, file, m, group);
        let signature = crate::borrow_signature(&db, file, m.name);
        check_sound(&db, &crate::rc_lowered(&db, &w, &signature)).is_ok()
    });
    fai_test_cases::value("combinedLoop", src, member, (sound, flattened, wrappers_sound))
}

#[test]
fn combined_calls_stay_direct_when_a_branch_also_forces_a_global() {
    let source = "module M\nlet endValue = String.length \"done\"\nlet left n = if n <= 0 then endValue else right (n - 1)\nlet right n = if n <= 0 then 0 else left (n - 1)\n";
    assert_eq!(mutual_combined(source, "left"), (true, true, true));
}

/// The reuse signature (accepted token size classes) of `name` in `src`.
pub(crate) fn reuse_sig(src: &str, name: &str) -> Vec<u32> {
    let (db, file) = db_with(src);
    assert_well_typed(&db, file).unwrap_or_else(|e| panic!("`{name}` {e}\n{src}"));
    let classes = crate::reuse_signature(&db, file, Symbol::intern(name)).0;
    fai_test_cases::value("reuseSignature", src, name, classes)
}

/// The reuse signature of `name` in the embedded standard-library module `module`
/// (e.g. `Dict`, `Set`), so the analysis is exercised against the real
/// weight-balanced-tree sources rather than only synthetic shapes.
pub(crate) fn std_reuse_sig(module: &str, name: &str) -> Vec<u32> {
    let mut db = FaiDatabase::new();
    let ids = fai_types::std_lib::load_std(&mut db);
    let want = Symbol::intern(module);
    let file = ids
        .into_iter()
        .filter_map(|id| db.source_file(id))
        .find(|&f| fai_resolve::module_name(&db, f).is_some_and(|m| m.0 == want))
        .expect("std module is loaded");
    let classes = crate::reuse_signature(&db, file, Symbol::intern(name)).0;
    fai_test_cases::embedded(&db, file, "reuseSignature", name, &classes);
    classes
}

/// Loads std and returns a database plus the `SourceFile` of module `module`.
fn std_db(module: &str) -> (FaiDatabase, SourceFile) {
    let mut db = FaiDatabase::new();
    let ids = fai_types::std_lib::load_std(&mut db);
    let want = Symbol::intern(module);
    let file = ids
        .into_iter()
        .filter_map(|id| db.source_file(id))
        .find(|&f| fai_resolve::module_name(&db, f).is_some_and(|m| m.0 == want))
        .expect("std module is loaded");
    (db, file)
}

/// Checks the emit-ready lowering of `name` in std module `module` is reference-
/// count sound, returning the first violation if any.
pub(crate) fn std_emit_sound(module: &str, name: &str) -> Result<(), String> {
    let (db, file) = std_db(module);
    let def = crate::rc_emit(&db, file, Symbol::intern(name));
    check_sound(&db, &def)?;
    fai_test_cases::embedded(&db, file, "ownership", name, ());
    Ok(())
}

/// Whether `name` in std module `module` has a token-taking specialized entry.
pub(crate) fn std_has_reuse_entry(module: &str, name: &str) -> bool {
    let (db, file) = std_db(module);
    let present = crate::rc_emit(&db, file, Symbol::intern(name)).reuse_entry.is_some();
    fai_test_cases::embedded(&db, file, "reuseEntry", name, present);
    present
}

/// Fails if `file` has any error-severity diagnostic. A program that does not
/// typecheck lowers to `Error` nodes that the soundness oracle accepts trivially,
/// so the corpus and generators must reject it explicitly.
pub(crate) fn assert_well_typed(db: &dyn Db, file: SourceFile) -> Result<(), String> {
    let diags = fai_types::check_file::accumulated::<fai_db::Diag>(db, file);
    let codes: Vec<&str> = diags
        .iter()
        .filter(|d| d.0.severity == fai_diagnostics::Severity::Error)
        .map(|d| d.0.code.as_str())
        .collect();
    if codes.is_empty() { Ok(()) } else { Err(format!("does not typecheck: {codes:?}")) }
}

// ---------------------------------------------------------------------------
// Reuse signatures: which forwarded reuse tokens a specialized entry accepts.
// ---------------------------------------------------------------------------

#[test]
fn balance_accepts_one_token() {
    // The weight-balanced rebalancer builds up to three same-size nodes (via the
    // inlined `bin`); a double rotation matches and resets all of its own children,
    // filling those, so a shorter rotation leaves exactly one construction free for
    // a token a caller (the search-path parent `insert`/`remove`) forwards.
    assert_eq!(std_reuse_sig("Dict", "balance"), vec![5]);
}

#[test]
fn set_balance_accepts_one_token() {
    // A `Set` node has four fields (size, left, element, right) rather than five.
    assert_eq!(std_reuse_sig("Set", "balance"), vec![4]);
}

#[test]
fn join_accepts_one_token() {
    // `join` builds a node on its small-difference branches, which a caller's token
    // can fill; its rebalancing branches forward to `balance` net of its own freed
    // child — one slot either way.
    assert_eq!(std_reuse_sig("Dict", "join"), vec![5]);
}

#[test]
fn union_is_a_pure_source() {
    // `union` builds nothing locally; it forwards its freed node to `join`, fully
    // spending `join`'s one slot, so it accepts no incoming token of its own.
    assert_eq!(std_reuse_sig("Dict", "union"), Vec::<u32>::new());
}

#[test]
fn intersection_is_a_pure_source() {
    assert_eq!(std_reuse_sig("Dict", "intersection"), Vec::<u32>::new());
}

#[test]
fn insert_fills_its_own_constructions() {
    // `insert` threads its freed search-path node into every construction it makes
    // (the empty/equal rebuild, the non-rebalancing `bin`) and forwards it on the
    // rebalance branch, so no slot is left for a caller's token — and nothing
    // forwards to `insert` anyway, so it gets no specialized entry.
    assert_eq!(std_reuse_sig("Dict", "insert"), Vec::<u32>::new());
}

#[test]
fn a_record_builder_accepts_its_field_class() {
    // A function whose tail builds a two-field record can recycle a forwarded
    // two-field cell.
    let src = indoc! {r#"
        module M

        type R = { a : Int, b : Int }

        mk : Int -> R
        let mk x = { a = x, b = x + 1 }
    "#};
    assert_eq!(reuse_sig(src, "mk"), vec![2]);
}

#[test]
fn flattened_mutual_members_do_not_advertise_unemitted_reuse_entries() {
    let src = "module M\ntype Cell = | Cell Int Int\nlet left n = if n <= 0 then Cell 11 31 else right (n - 1)\nlet right n = if n <= 0 then Cell 20 22 else left (n - 1)\n";
    assert_eq!(mutual_member_groups(src), vec![vec!["left".to_owned(), "right".to_owned()]]);
    assert!(reuse_sig(src, "left").is_empty());
}

#[track_caller]
fn check_uniform_loop_slots(src: &str) {
    use fai_core::ir::{CExpr, ExprKind as K};
    use fai_resolve::LocalId;
    fn check_words(e: &CExpr, slots: &[LocalId]) {
        if let K::Local(l) = e.kind
            && slots.contains(&l)
        {
            assert_eq!(e.ty, fai_types::Ty::Error, "specialized shared loop slot {l:?}");
        }
        crate::reuse_sig::e_children(e, &mut |child| check_words(child, slots));
    }

    let (db, file) = db_with(src);
    assert_well_typed(&db, file).unwrap();
    let groups = crate::mutual_groups(&db, file);
    let [group] = groups.groups.as_slice() else { panic!("expected one group: {groups:?}") };
    let combined = crate::combined_lowered(&db, file, group);
    let slots = &combined.entry().params;
    check_words(&combined.entry().body, slots);
    let rc = crate::rc_lowered(&db, &combined, &crate::BorrowSig(vec![false; group.arity]));
    check_sound(&db, &rc).unwrap();
    assert!(matches!(rc.entry().body.kind, K::Join { .. }), "{}", pretty_def(&rc));
    check_words(&rc.entry().body, slots);
    assert!(rc.data_shapes[0].iter().all(|(l, _)| !slots.contains(l)));
    // The alternate backend gives each member its own block parameters.
    // Transfer the member set to check every incoming edge and wrapper.
    let names: Vec<_> = group.members.iter().map(|id| id.name.as_str()).collect();
    fai_test_cases::program("loopTransfers", src, "", names);
}

#[test]
fn padding_cannot_inherit_the_wider_members_function_type() {
    check_uniform_loop_slots(indoc! {r#"
        module M
        let choose n k = if n <= 0 then k 40 else apply (n - 1) "payload" k
        let apply n s k = if s = "" then 0 else choose n k
    "#});
}

#[test]
fn equal_arity_members_keep_immediates_and_pairs_distinct() {
    check_uniform_loop_slots(indoc! {r#"
        module M
        let a n flag = if n <= 0 then 42 else if flag then b (n - 1) ("x", "y") else b n ("x", "z")
        let b n pair = if n <= 0 then 42 else a (n - 1) (pair = ("x", "y"))
    "#});
}

#[test]
fn three_members_can_reuse_a_slot_at_different_widths() {
    check_uniform_loop_slots(indoc! {r#"
        module M
        let a n = if n <= 0 then 42 else b n 9223372036854775807
        let b n x = c n (x, "s") 3.5
        let c n pair y = if pair = (0, "") || y < 0.0 then 0 else a (n - 1)
    "#});
}

#[test]
fn a_non_constructing_function_accepts_nothing() {
    // `size`-style readers build nothing, so they accept no forwarded token.
    assert_eq!(std_reuse_sig("Dict", "size"), Vec::<u32>::new());
}

#[test]
fn reuse_class_of_a_tuple_is_its_arity() {
    let db = FaiDatabase::new();
    let ty = fai_types::Ty::Tuple(vec![fai_types::Ty::int(), fai_types::Ty::int()]);
    assert_eq!(crate::reuse_class(&db, &ty), Some(2));
}

#[test]
fn reuse_class_of_a_scalar_is_none() {
    let db = FaiDatabase::new();
    assert_eq!(crate::reuse_class(&db, &fai_types::Ty::int()), None);
}

#[test]
fn reuse_class_of_a_list_is_a_cons_cell() {
    let db = FaiDatabase::new();
    let ty = fai_types::Ty::list(fai_types::Ty::int());
    assert_eq!(crate::reuse_class(&db, &ty), Some(2));
}

// ---------------------------------------------------------------------------
// Emit-ready lowering: forwarded reuse tokens and specialized entries.
// ---------------------------------------------------------------------------

#[test]
fn balance_gets_a_specialized_entry() {
    // `balance` accepts a token, so its emit-ready lowering carries a token-taking
    // entry for callers to forward into.
    assert!(std_has_reuse_entry("Dict", "balance"));
    assert!(std_has_reuse_entry("Set", "balance"));
}

#[test]
fn a_pure_source_gets_no_specialized_entry() {
    // `union`/`insert` accept no token, so no specialized entry is built.
    assert!(!std_has_reuse_entry("Dict", "union"));
    assert!(!std_has_reuse_entry("Dict", "insert"));
}

#[test]
fn insert_forwards_its_freed_node_to_balance() {
    // The rebalance branch used to free the matched search-path node (`free-reuse`)
    // and call `balance`; the emit-ready lowering forwards that token into the call
    // (recorded as `@balance … @%token`) instead, so `balance` recycles it.
    let (db, file) = std_db("Dict");
    let pretty = pretty_def(&crate::rc_emit(&db, file, Symbol::intern("insert")));
    fai_test_cases::embedded(&db, file, "forwards", "insert", "Dict.balance");
    // Every `balance` call is a forwarding call: `(app @balance <args> @%token)`,
    // its argument list ending in a forwarded reuse token (`@%n`) rather than the
    // token being freed before the call. (Local slot numbers are not pinned, as
    // they shift with unrelated lowering changes.)
    assert!(pretty.contains("@balance"), "insert should call balance:\n{pretty}");
    for (i, _) in pretty.match_indices("@balance") {
        let call = pretty[i..].split(')').next().unwrap_or_default();
        assert!(
            call.contains("@%"),
            "the balance call should carry a forwarded reuse token: `{call}`\n{pretty}"
        );
    }
}

#[test]
fn reverse_recycles_a_unique_spine() {
    // `List.reverse` delegates to the tail-recursive `reverseOnto`, which builds
    // `x :: acc` from the cell it just matched (`x :: rest`). The emit-ready
    // lowering resets that dead cell and reuses it for the new cons
    // (`reset % … ; data@% …`), so reversing a uniquely-owned list allocates no
    // fresh spine — which is what keeps `List.foldr` allocation-free on a unique
    // list (it folds left over `reverse xs`).
    let (db, file) = std_db("List");
    let pretty = pretty_def(&crate::rc_emit(&db, file, Symbol::intern("reverseOnto")));
    fai_test_cases::embedded(&db, file, "reuse", "reverseOnto", true);
    assert!(pretty.contains("reset %"), "reverseOnto should reset the matched cell:\n{pretty}");
    assert!(
        pretty.contains("data@%"),
        "reverseOnto should reuse the reset cell for `x :: acc`:\n{pretty}"
    );
}

#[test]
fn rc_emit_insert_is_sound() {
    std_emit_sound("Dict", "insert").unwrap();
}

#[test]
fn rc_emit_balance_is_sound() {
    std_emit_sound("Dict", "balance").unwrap();
}

#[test]
fn rc_emit_remove_is_sound() {
    std_emit_sound("Dict", "remove").unwrap();
}

#[test]
fn rc_emit_union_is_sound() {
    std_emit_sound("Dict", "union").unwrap();
}

#[test]
fn rc_emit_set_insert_is_sound() {
    std_emit_sound("Set", "insert").unwrap();
}

// ---------------------------------------------------------------------------
// Snapshot tests: exact dup/drop placement.
// ---------------------------------------------------------------------------

#[test]
fn identity_passes_ownership_through() {
    let got = rc_of(
        indoc! {r#"
            module M

            let id x = x
        "#},
        "id",
    );
    // Ownership flows straight out: no dup, no drop.
    assert_eq!(got, "fn0(%0) = %0\n");
}

#[test]
fn arithmetic_consumes_each_operand() {
    let got = rc_of(
        indoc! {r#"
            module M

            let add x y = x + y
        "#},
        "add",
    );
    // The primitive consumes both operands; nothing to dup or drop.
    assert_eq!(got, "fn0(%0, %1) = (+ %0 %1)\n");
}

#[test]
fn unused_argument_is_borrowed() {
    let got = rc_of(
        indoc! {r#"
            module M

            let k x y = x
        "#},
        "k",
    );
    // `x` is returned (owned); the unused `y` is borrowed, so the caller releases
    // it rather than `k`.
    assert_eq!(got, "fn0(%0, %1) = %0\n");
}

#[test]
fn reused_binding_is_duplicated_once() {
    let got = rc_of(
        indoc! {r#"
            module M

            let f a =
              let b = a + 1
              b + b
        "#},
        "f",
    );
    assert_eq!(got, "fn0(%0) = (let %1 = (+ %0 1); (dup %1; (+ %1 %1)))\n");
}

#[test]
fn captures_dup_on_use_and_are_never_dropped() {
    let got = rc_of(
        indoc! {r#"
            module M

            public twice : ('a -> 'a) -> 'a -> 'a
            let twice f = fun x -> f (f x)
        "#},
        "twice",
    );
    // `f` moves into the closure env (no dup at the last use). In the lifted
    // body, A-normal form names the inner `f x`; the captured `f` is duplicated
    // per use and never dropped, and `x`/the temporary are consumed.
    // The closure is returned (escapes), so it stays a heap cell.
    assert_eq!(
        got,
        "fn0(%0) = (closure/heap fn1 [%0])\n\
         fn1(%1) [caps %0] = (let %2 = (dup %0; (app %0 %1)); (dup %0; (app %0 %2)))\n"
    );
}

// ---------------------------------------------------------------------------
// Argument borrowing.
// ---------------------------------------------------------------------------

#[test]
fn caller_lends_a_borrowed_argument_without_duplicating() {
    // `len` borrows its list, so `count` — which only forwards `xs` to two `len`
    // calls — lends it to each rather than duplicating it (the churn win), and is
    // *itself* inferred to borrow `xs` (inter-procedural borrowing). A borrowed
    // parameter is released by the caller, so `count` neither dups nor drops it.
    let got = rc_of(
        indoc! {r#"
            module M

            let len xs =
              match xs with
              | [] -> 0
              | _ :: r -> 1 + len r

            let count xs = len xs + len xs
        "#},
        "count",
    );
    assert!(!got.contains("dup"), "a borrowed argument is lent, not duplicated: {got}");
    assert_eq!(
        got.matches("drop").count(),
        0,
        "count forwards its parameter to a borrowing function, so it borrows it too \
         (the caller releases it): {got}"
    );
}

// ---------------------------------------------------------------------------
// Reuse firing: a matched, reconstructed data cell is reset and recycled in
// place; pure inspectors and fresh constructions carry no reuse token. (The
// runtime makes the final per-cell decision from uniqueness and size; here we
// pin that the *opportunity* is emitted exactly where the source destructures
// and rebuilds.)
// ---------------------------------------------------------------------------

/// Reference-counts `name`, asserting it typechecks first so a marker assertion
/// is never made vacuously over `Error` nodes.
pub(crate) fn rc_checked(src: &str, name: &str) -> String {
    checked_body(src, name, false)
}

/// Capture the loop and ownership tree passed to the exact rendering assertion.
pub(crate) fn tail_checked(src: &str, name: &str) -> String {
    checked_body(src, name, true)
}

fn checked_body(src: &str, name: &str, tail: bool) -> String {
    let (db, file) = db_with(src);
    assert_well_typed(&db, file).unwrap_or_else(|e| panic!("`{name}` {e}\n{src}"));
    let def = rc(&db, file, Symbol::intern(name));
    fai_test_cases::program("rc", src, name, def.entry().params.len());
    if tail && fai_test_cases::enabled() {
        check_sound(&db, &def).unwrap();
        let wire = wire_definition(&db, &def);
        fai_test_cases::program("tailGraph", src, name, &wire.fns);
    }
    pretty_def(&def)
}

/// Keep the predicate over the Rust rendering available for independent replay.
pub(crate) fn observed_rc<'a>(src: &'a str, name: &'a str) -> fai_test_cases::Printed<'a> {
    fai_test_cases::Printed::new("ownerOp", src, name, rc_checked(src, name))
}

// ---------------------------------------------------------------------------
// Abstract reference-count interpreter (the soundness oracle).
// ---------------------------------------------------------------------------

/// Checks soundness of `def` using `db`'s real borrow signatures for direct calls.
pub(crate) fn check_sound(db: &dyn Db, def: &LoweredDef) -> Result<(), String> {
    let borrows = |d: DefId, nargs: usize| -> Vec<bool> {
        let Some(cf) = db.source_file(d.file) else { return vec![false; nargs] };
        let sig = crate::borrow_signature(db, cf, d.name);
        if sig.exploitable_at(nargs) { sig.0.clone() } else { vec![false; nargs] }
    };
    crate::check_rc(def, &borrows)
}

#[test]
fn verifier_rejects_a_borrowed_initializer_without_a_local_owner() {
    let (db, file) =
        db_with("module M\nlet text = Int.toString 42\nlet size = String.length text\n");
    let name = Symbol::intern("size");
    let raw = fai_core::core_inlined(&db, file, name);
    let error = check_sound(&db, &raw).unwrap_err();
    assert!(error.contains("borrowed argument has no local owner"), "{error}");
    check_sound(&db, &rc(&db, file, name)).unwrap();
}

#[test]
fn verifier_checks_an_earlier_loan_after_a_later_transfer() {
    let (db, file) = db_with("module M\nlet second x y = y\nlet both x = second x x\n");
    let name = Symbol::intern("both");
    let raw = fai_core::core_inlined(&db, file, name);
    let error = check_sound(&db, &raw).unwrap_err();
    assert!(error.contains("borrow of released/unbound"), "{error}");
    check_sound(&db, &rc(&db, file, name)).unwrap();
}

// ---------------------------------------------------------------------------
// Closure escape inference.
// ---------------------------------------------------------------------------

#[test]
fn higher_order_param_may_escape_through_under_application() {
    // Unknown runtime arity may retain `f` in the returned partial application.
    assert_eq!(escape_sig("module M\nlet apply f x = f x", "apply"), [true, true]);
}

#[test]
fn map_like_combinator_param_requires_saturation_evidence() {
    // `map` can return partial applications that retain its function. A call-site
    // arity proof can still establish confinement for a saturated lambda.
    let src = indoc! {r#"
        module M

        let map f xs =
          match xs with
          | [] -> []
          | x :: rest -> f x :: map f rest
    "#};
    assert_eq!(escape_sig(src, "map"), [true, true]);
}

#[test]
fn fold_like_combinator_param_requires_saturation_evidence() {
    // A function-valued accumulator may be a partial application retaining `f`.
    let src = indoc! {r#"
        module M

        let foldl f acc xs =
          match xs with
          | [] -> acc
          | x :: rest -> foldl f (f acc x) rest
    "#};
    assert_eq!(escape_sig(src, "foldl"), [true, true, true]);
}

#[test]
fn captured_into_a_returned_closure_escapes() {
    // `compose` returns a closure capturing both parameters, so each escapes (the
    // closure outlives the call).
    assert_eq!(escape_sig("module M\nlet compose g f = fun x -> g (f x)", "compose"), [true, true]);
}

#[test]
fn returned_parameter_escapes() {
    // A parameter returned directly escapes its activation.
    assert_eq!(escape_sig("module M\nlet id x = x", "id"), [true]);
}

#[test]
fn parameter_stored_in_a_constructor_escapes() {
    // A parameter placed in a constructed value (which may outlive the call)
    // escapes.
    assert_eq!(escape_sig("module M\nlet dup x = (x, x)", "dup"), [true]);
}

#[test]
fn inspected_parameter_does_not_escape() {
    // A parameter only read by a projection (not stored) does not escape. The
    // signature pins the record closed (monomorphic field access); without it
    // inference generalizes to a row-polymorphic open record, which — only ever
    // called curried — is conservatively all-escape.
    let src = indoc! {r#"
        module M

        type Box = { v : Int }

        unwrap : Box -> Int
        let unwrap b = b.v
    "#};
    assert_eq!(escape_sig(src, "unwrap"), [false]);
}

/// Every definition transitively reachable from a program's `main` (including the
/// standard library and the `Runtime` value binding) must be reference-count
/// sound. This guards leaks the single-definition corpus cannot reach — e.g.
/// projecting a method off a forced top-level interface instance.
#[test]
fn rc_is_sound_over_a_whole_program() {
    let src = indoc! {r#"
        module M

        interface Thing =
          a : Unit -> Int
          b : Unit -> Int

        let inst = { Thing with a u = 1, b u = 2 }

        public main : Runtime -> Unit / { Console }
        let main runtime =
          let total = inst.a () + inst.b ()
          runtime.console.writeLine (Int.toString total)
    "#};
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source("M.fai".into(), src.to_owned());
    let user = db.source_file(id).unwrap();
    let mut files = std::collections::HashMap::new();
    for f in db.all_source_files() {
        files.insert(f.source(&db), f);
    }
    let entry = fai_resolve::DefId::new(user.source(&db), Symbol::intern("main"));
    let runtime = fai_resolve::DefId::new(
        fai_resolve::prelude_module_file(&db).expect("prelude module").source(&db),
        Symbol::intern("defaultRuntime"),
    );
    let mut seen = std::collections::HashSet::new();
    let mut work = vec![entry, runtime];
    while let Some(def) = work.pop() {
        if !seen.insert(def) {
            continue;
        }
        let Some(&file) = files.get(&def.file) else { continue };
        let lowered = rc(&db, file, def.name);
        work.extend(lowered.referenced_globals());
        if let Err(e) = check_sound(&db, &lowered) {
            panic!("rc unsound for `{}`: {e}\n{}", def.name.as_str(), pretty_def(&lowered));
        }
    }
    fai_test_cases::program("wholeProgram", src, "main", ["M.main", "Prelude.defaultRuntime"]);
}

/// Runs SROA on a one-line function whose body returns its fixed-shape
/// float-aggregate parameter, under a hand-built ABI with the given result
/// representation, and returns the rewritten body. A spread result keeps the
/// aggregate in registers; a uniform result returns it boxed. (Exercised
/// directly because the boxed-return path is reached only when the target's
/// return-register budget is below the aggregate's width — host-independent here,
/// where an end-to-end demotion would not trigger on a wide-budget host.)
#[track_caller]
fn sroa_return_tail(ret: fai_core::ir::Repr) -> fai_core::ir::CExpr {
    use fai_core::ir::{CExpr, ExprKind as K, FnAbi, Repr};
    use fai_resolve::LocalId;
    use fai_types::{Con, Ty};
    let abi = FnAbi {
        params: vec![Repr::Spread(vec![Repr::ScalarFloat, Repr::ScalarFloat])],
        ret,
        register_abi: true,
    };
    let params = vec![LocalId::from_index(0)];
    let ffa = Ty::Tuple(vec![Ty::Con(Con::Float), Ty::Con(Con::Float)]);
    let body = CExpr::new(K::Local(LocalId::from_index(0)), ffa);
    let db = FaiDatabase::new();
    let mut next = 1usize;
    let (out, spread) = crate::sroa::sroa_fn(&db, body, &abi, &params, &mut next);
    assert_eq!(spread.len(), 1, "one parameter");
    assert!(spread[0].is_some(), "the FFA parameter is decomposed into components");
    out
}

#[test]
fn boxed_return_reassembles_decomposed_aggregate() {
    use fai_core::ir::{ExprKind as K, Repr};
    // A result wider than the return-register budget (here forced via a uniform
    // result ABI): the decomposed FFA in tail position is reassembled into a cell.
    let out = sroa_return_tail(Repr::Uniform);
    let K::Let { value, body, .. } = &out.kind else {
        panic!("a boxed FFA return materializes a cell, got {:?}", out.kind);
    };
    assert!(matches!(value.kind, K::MakeData { .. }), "the tail FFA is reassembled into a cell");
    assert!(matches!(body.kind, K::Local(_)), "the boxed cell local is returned");
}

#[test]
fn register_return_stays_spread() {
    use fai_core::ir::{ExprKind as K, Repr};
    // A within-budget result is returned multi-value (a `Spread` tail), no cell.
    let out = sroa_return_tail(Repr::Spread(vec![Repr::ScalarFloat, Repr::ScalarFloat]));
    assert!(
        matches!(out.kind, K::Spread { .. }),
        "a register FFA return is a Spread, got {:?}",
        out.kind
    );
}
