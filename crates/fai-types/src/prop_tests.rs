//! Property-based tests for the type representation and the solver.
//!
//! These exercise invariants that are hard to cover with examples: unification
//! laws (reflexivity, symmetry, idempotence), rendering stability, and that
//! generalize/instantiate round-trips preserve a type's shape.

use proptest::prelude::*;

use crate::infer::{InferCtx, SolveTy};
use crate::ty::{Con, Scheme, Ty, TyVarId};
use crate::type_observations as observations;

/// Generates an arbitrary (closed-ish) `Ty`. Variables are drawn from a small
/// pool so collisions — and thus interesting unifications — actually happen.
fn ty_strategy() -> impl Strategy<Value = Ty> {
    let leaf = prop_oneof![
        (0u32..4).prop_map(|n| Ty::Var(TyVarId(n))),
        Just(Ty::Con(Con::Int)),
        Just(Ty::Con(Con::Float)),
        Just(Ty::Con(Con::Bool)),
        Just(Ty::Con(Con::String)),
        Just(Ty::Con(Con::Char)),
        Just(Ty::Unit),
    ];
    leaf.prop_recursive(5, 32, 3, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(a, b)| Ty::arrow(a, b)),
            inner.clone().prop_map(Ty::list),
            prop::collection::vec(inner.clone(), 2..4).prop_map(Ty::Tuple),
        ]
    })
}

/// Converts a reified `Ty` into a solver type with the same structure (variables
/// map to themselves), so we can feed generated types to the solver.
fn to_solve(ty: &Ty) -> SolveTy {
    match ty {
        Ty::Var(v) => SolveTy::Var(*v),
        Ty::Con(c) => SolveTy::Con(*c),
        Ty::Adt(adt) => SolveTy::Adt(*adt),
        Ty::Interface(i) => SolveTy::Interface(*i),
        Ty::Unit => SolveTy::Unit,
        Ty::Error => SolveTy::Error,
        // The generator never produces interface effect arguments.
        Ty::EffectArg(_) => unreachable!("generator never produces effect arguments"),
        Ty::App(f, a) => SolveTy::App(std::rc::Rc::new(to_solve(f)), std::rc::Rc::new(to_solve(a))),
        // The generator never produces effects; arrows convert as pure.
        Ty::Arrow(f, a, _) => SolveTy::arrow(to_solve(f), to_solve(a)),
        Ty::Tuple(elems) => SolveTy::Tuple(elems.iter().map(to_solve).collect()),
        // The generator never produces records; convert structurally for totality.
        Ty::Record(row) => SolveTy::Record(crate::infer::ctx::SolveRow {
            fields: row.fields.iter().map(|(l, t)| (*l, to_solve(t))).collect(),
            tail: crate::infer::ctx::RowTail::Closed,
        }),
    }
}

/// A context with `n` fresh unconstrained variables allocated (ids 0..n), so a
/// generated type's variables (drawn from 0..4) are valid.
fn ctx_with_vars(n: u32) -> InferCtx {
    let mut cx = InferCtx::new();
    for _ in 0..n {
        let _ = cx.fresh();
    }
    cx
}

proptest! {
    // Unification is reflexive: any type unifies with itself.
    #[test]
    fn unify_is_reflexive(ty in ty_strategy()) {
        let mut cx = ctx_with_vars(4);
        let s = to_solve(&ty);
        prop_assert!(observations::equation(&ty, "same", &mut cx, &s, &s).is_some());
    }

    // Unification is symmetric in success/failure: unify(a, b) succeeds iff
    // unify(b, a) succeeds. (Run on independent contexts so bindings don't leak.)
    #[test]
    fn unify_is_symmetric(a in ty_strategy(), b in ty_strategy()) {
        let sa = to_solve(&a);
        let sb = to_solve(&b);

        let mut cx1 = ctx_with_vars(4);
        let pair = Ty::Tuple(vec![a.clone(), b.clone()]);
        let forward = observations::equation(&pair, "pair", &mut cx1, &sa, &sb).is_some();

        let mut cx2 = ctx_with_vars(4);
        let reversed = Ty::Tuple(vec![b.clone(), a.clone()]);
        let backward = observations::equation(&reversed, "pair", &mut cx2, &sb, &sa).is_some();

        prop_assert_eq!(forward, backward, "a = {:?}, b = {:?}", a, b);
    }

    // After a successful unification, both sides resolve to the same reified type.
    #[test]
    fn unify_makes_sides_equal(a in ty_strategy(), b in ty_strategy()) {
        let mut cx = ctx_with_vars(4);
        let sa = to_solve(&a);
        let sb = to_solve(&b);
        let pair = Ty::Tuple(vec![a, b]);
        if let Some((left, right)) = observations::equation(&pair, "pair", &mut cx, &sa, &sb) {
            prop_assert_eq!(left, right);
            prop_assert_eq!(cx.reify(&sa), cx.reify(&sb));
        }
    }

    // Rendering is total and stable: rendering the same scheme twice agrees, and
    // a non-error type never renders empty.
    #[test]
    fn render_is_stable(ty in ty_strategy()) {
        let scheme = Scheme::new(vec![TyVarId(0), TyVarId(1), TyVarId(2), TyVarId(3)], ty);
        let a = observations::rendered(&scheme);
        let b = observations::rendered(&scheme);
        prop_assert_eq!(&a, &b);
        prop_assert!(!a.is_empty());
    }

    // Reification is stable: reifying a solver type twice yields equal types
    // (the renumbering is a deterministic function of structure).
    #[test]
    fn reify_is_stable(ty in ty_strategy()) {
        let cx = ctx_with_vars(4);
        let s = to_solve(&ty);
        let first = cx.reify(&s);
        let second = cx.reify(&s);
        prop_assert_eq!(observations::reified(&ty, &first), observations::reified(&ty, &second));
        prop_assert_eq!(first, second);
    }

    #[test]
    fn record_reification_preserves_sharing_under_field_permutation(
        entries in prop::collection::vec((0u32..4, any::<u16>()), 2..18)
    ) {
        let cx = ctx_with_vars(4);
        let mut fields: Vec<_> = entries.iter().enumerate().map(|(index, &(id, order))| {
            let label = fai_syntax::Symbol::intern(&format!("item{index}"));
            (order, (label, SolveTy::Var(TyVarId(id))))
        }).collect();
        let scheme = |fields: Vec<_>| {
            let result = crate::infer::generalize(&cx, &SolveTy::Record(crate::infer::ctx::SolveRow {
                fields: fields.clone(),
                tail: crate::infer::ctx::RowTail::Closed,
            }));
            (observations::record(&fields, &result), result)
        };
        let initial = scheme(fields.iter().map(|(_, pair)| pair.clone()).collect());
        fields.sort_by_key(|(order, _)| *order);
        let permuted = scheme(fields.into_iter().map(|(_, pair)| pair).collect());
        prop_assert_eq!(initial, permuted);
    }

    // Unifying a fresh variable with any type always succeeds and binds it.
    #[test]
    fn fresh_var_unifies_with_anything(ty in ty_strategy()) {
        let mut cx = ctx_with_vars(4);
        let v = cx.fresh();
        let s = to_solve(&ty);
        let answer = observations::equation(&ty, "fresh", &mut cx, &v, &s);
        prop_assert!(answer.is_some(), "fresh variable was rejected");
        if let Some((left, right)) = answer {
            prop_assert_eq!(left, right);
        }
        prop_assert_eq!(cx.reify(&v), cx.reify(&s));
    }
}
