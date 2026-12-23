//! Allocation decisions and incremental guarantees of arity-aware escape analysis.

use fai_db::{Db, FaiDatabase};

use super::*;

fn marked(body: &str) -> fai_test_cases::Printed<'static> {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let source = format!("module M\n{body}\n");
    let id = db.add_source("M.fai".into(), source.clone());
    let file = db.source_file(id).unwrap();
    let mut lowered = (*core(&db, file, Symbol::intern("make"))).clone();
    mark_escaping_closures(&db, &mut lowered);
    fai_test_cases::Printed::new("closureAccess", source, "make", fai_core::pretty_def(&lowered))
}

#[test]
fn under_applied_inline_lambda_stays_heap_allocated() {
    let body = marked("let make seed = (fun x y -> seed + x + y) 1");
    assert!(body.contains("closure/heap"), "{body}");
    assert!(!body.contains("closure/stack"), "{body}");
}

#[test]
fn returned_let_bound_partial_application_stays_heap_allocated() {
    let body = marked("let add a b = a + b\nlet make seed =\n  let partial = add seed\n  partial");
    assert!(body.contains("(app @add"), "{body}");
    assert!(!body.contains("app stack"), "{body}");
}

#[test]
fn returned_conditional_alias_keeps_both_closures_on_the_heap() {
    let body = marked(
        "let make seed flag =\n  let first = fun x -> seed + x\n  let second = fun x -> seed - x\n  let chosen = if flag then first else second\n  chosen",
    );
    assert_eq!(body.occurrences("closure/heap"), 2, "{body}");
    assert!(!body.contains("closure/stack"), "{body}");
}

#[test]
fn saturated_inline_lambda_still_stack_allocates() {
    let body = marked("let make seed = (fun x -> seed + x) 1");
    assert!(body.contains("closure/stack"), "{body}");
}

#[test]
fn a_fresh_callback_carried_by_a_self_call_owns_its_storage() {
    let body = marked("let make n old = if n = 0 then old 0 else make (n - 1) (fun x -> x + n)");
    assert!(body.contains("closure/heap"), "{body}");
    assert!(!body.contains("closure/stack"), "{body}");
}

#[test]
fn both_conditional_aliases_of_carried_partials_own_their_storage() {
    let body = marked(
        "let add a b = a + b\nlet make n f =\n  let left = add n\n  let right = add (n + 1)\n  let next = if n = 1 then left else right\n  if n = 0 then f 1 else make (n - 1) next",
    );
    assert_eq!(body.occurrences("(app @add"), 2, "{body}");
    assert!(!body.contains("app stack"), "{body}");
}

#[test]
fn a_callback_from_an_outer_frame_can_still_be_lent_to_a_loop() {
    let body = marked(
        "let go n f = if n = 0 then f 1 else go (n - 1) f\nlet make n = go n (fun x -> x + n)",
    );
    assert!(body.contains("closure/stack"), "{body}");
}

#[test]
fn generic_map_records_an_arity_requirement() {
    let mut db = FaiDatabase::new();
    let id = db.add_source("M.fai".into(), "module M\nlet map f xs =\n  match xs with\n  | [] -> []\n  | x :: rest -> f x :: map f rest\n".into());
    let file = db.source_file(id).unwrap();
    let actual: Vec<i64> = escape_profile(&db, file, Symbol::intern("map"))
        .into_iter()
        .map(|usage| match usage {
            EscapeUse::Applied(n) => i64::try_from(n).unwrap(),
            EscapeUse::Never => -1,
            EscapeUse::Always => -2,
        })
        .collect();
    let observed: Vec<_> = fai_test_cases::checked_value(&db, file, "escapeArity", "map", actual)
        .into_iter()
        .map(|usage| match usage {
            -1 => EscapeUse::Never,
            -2 => EscapeUse::Always,
            n => EscapeUse::Applied(usize::try_from(n).unwrap()),
        })
        .collect();
    assert_eq!(observed, [EscapeUse::Applied(1), EscapeUse::Always]);
}

#[test]
fn under_application_through_a_generic_helper_stays_on_the_heap() {
    let body = marked("let apply f x = f x\nlet make seed = apply (fun x y -> seed + x + y) 1");
    assert!(body.contains("closure/heap"), "{body}");
    assert!(!body.contains("closure/stack"), "{body}");
}

#[test]
fn known_saturated_argument_satisfies_a_generic_helpers_requirement() {
    let body = marked("let apply f x = f x\nlet make seed = apply (fun x -> seed + x) 1");
    assert!(body.contains("closure/stack"), "{body}");
}

#[test]
fn arity_profile_changes_update_callers_and_match_clean_analysis() {
    let helper =
        "module Helper\npublic apply : ('a -> 'b / 'e) -> 'a -> 'b / 'e\nlet apply f x = f x\n";
    let caller = "module Caller\nlet make seed = Helper.apply (fun x -> seed + x) 1\n";
    let load = |helper: &str| {
        let mut db = FaiDatabase::new();
        fai_types::std_lib::load_std(&mut db);
        db.add_source("Helper.fai".into(), helper.into());
        let id = db.add_source("Caller.fai".into(), caller.into());
        let file = db.source_file(id).unwrap();
        (db, file)
    };
    let (mut db, file) = load(helper);
    let name = Symbol::intern("make");
    let before = crate::rc(&db, file, name);
    assert!(fai_core::pretty_def(&before).contains("closure/stack"));
    db.enable_event_log();
    let commented = format!("{helper}// comment\n");
    db.add_source("Helper.fai".into(), commented.clone());
    assert_eq!(before, crate::rc(&db, file, name));
    let events = db.take_events();
    assert!(!events.iter().any(|e| e.contains("rc(")), "{events:?}");
    let changed =
        helper.replace("let apply f x = f x", "let apply f x =\n  let stored = (f, f)\n  f x");
    db.add_source("Helper.fai".into(), changed.clone());
    let after = crate::rc(&db, file, name);
    assert!(fai_core::pretty_def(&after).contains("closure/heap"));
    let (clean, clean_file) = load(&changed);
    assert_eq!(after, crate::rc(&clean, clean_file, name));
    let revisions = [
        &[("Caller.fai", caller), ("Helper.fai", helper)][..],
        &[("Caller.fai", caller), ("Helper.fai", &commented)][..],
        &[("Caller.fai", caller), ("Helper.fai", &changed)][..],
    ];
    if let Some(observed) = fai_test_cases::revisions(&revisions, true) {
        let first = &observed[0].0["definitions"]["Caller.make"];
        let moved = &observed[1].0["definitions"]["Caller.make"];
        let edited = &observed[2].0["definitions"]["Caller.make"];
        assert_eq!(first["definition"]["entry"]["closures"][0][1], "stack");
        assert_eq!(first["owned"], moved["owned"]);
        assert_eq!(edited["definition"]["entry"]["closures"][0][1], "heap");
        assert_eq!(observed[2].0, observed[2].1);
    }
}
