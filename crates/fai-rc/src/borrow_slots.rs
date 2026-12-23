//! Borrows nonescaping array data slots when their owner's lifetime is proven.

use fai_core::ir::{CExpr, DataShape, ExprKind as K, FieldIndex, Lit, Prim};
use fai_db::Db;
use fai_resolve::LocalId;
use fai_types::{Con, Ty};
use rustc_hash::FxHashMap;

use crate::is_boxed_data_ty;

pub(crate) fn rewrite(db: &dyn Db, body: &mut CExpr) {
    children(body, &mut |child| rewrite(db, child));
    let K::Let { local, value, body } = &mut body.kind else { return };
    let K::Prim { op: Prim::ArrayGet, args } = &value.kind else { return };
    let Some(K::Local(parent)) = args.first().map(|arg| &arg.kind) else { return };
    if !is_boxed_data_ty(&value.ty) || fai_core::niche_scheme(db, &value.ty).is_some() {
        return;
    }
    let mut state = State { parent_alive: true, slot_live: true, strict: false };
    if inspect(db, body, *local, *parent, &mut state, &mut 1024) {
        let K::Prim { op, .. } = &mut value.kind else { unreachable!() };
        *op = Prim::ArrayPeek;
        remove_drops(body, *local);
    }
}

/// Removes an acquire/release pair after borrowed-slot rewriting has fixed the
/// owner's lifetime. An intervening parent release keeps the projection intact.
pub(crate) fn remove_discarded_projections(e: &mut CExpr) {
    children(e, &mut remove_discarded_projections);
    let K::Let { local, value, body } = &e.kind else { return };
    if matches!(&value.kind, K::DataField { base, .. } if matches!(base.kind, K::Local(_)))
        && matches!(body.kind, K::Drop { local: dropped, .. } if dropped == *local)
    {
        let K::Let { body, .. } = std::mem::replace(&mut e.kind, K::Error) else { unreachable!() };
        let K::Drop { body, .. } = body.kind else { unreachable!() };
        *e = *body;
    }
}

/// Borrows statically uniform fields when every use fits within the containing
/// value's lifetime, following borrowed array slots back to their true owner.
pub(crate) fn borrow_fields(db: &dyn Db, body: &mut CExpr, shapes: &[(LocalId, DataShape)]) {
    fn walk(
        db: &dyn Db,
        e: &mut CExpr,
        shapes: &[(LocalId, DataShape)],
        owners: &mut FxHashMap<LocalId, LocalId>,
    ) {
        let K::Let { local, value, body } = &mut e.kind else {
            children(e, &mut |child| walk(db, child, shapes, owners));
            return;
        };
        walk(db, value, shapes, owners);
        if let K::Prim { op: Prim::ArrayPeek | Prim::DataPeek, args } = &value.kind
            && let Some(K::Local(parent)) = args.first().map(|arg| &arg.kind)
        {
            owners.insert(*local, owners.get(parent).copied().unwrap_or(*parent));
        }
        if let K::DataField { base, index: FieldIndex::Const(index), scalar: false, niche: None } =
            &value.kind
            && let K::Local(parent) = base.kind
            && !matches!(
                value.ty,
                Ty::Error | Ty::Unit | Ty::Con(Con::Int | Con::Float | Con::Bool | Con::Char)
            )
            // These boundaries consume the acquired cell during conversion.
            // A borrowed field must keep its uniform representation throughout.
            && fai_core::niche_scheme(db, &value.ty).is_none()
            && fai_core::ir::ffa_arity(&value.ty).is_none()
            && let Ok(shape) = shapes.binary_search_by_key(&parent.index(), |(id, _)| id.index())
            && (*index >= 64 || shapes[shape].1.scalars & (1u64 << index) == 0)
        {
            let owner = owners.get(&parent).copied().unwrap_or(parent);
            let mut state = State {
                parent_alive: true,
                slot_live: true,
                strict: !crate::data_shapes::is_resource_free(db, &value.ty),
            };
            if inspect(db, body, *local, owner, &mut state, &mut 1024) {
                let args = vec![
                    (**base).clone(),
                    CExpr::new(K::Lit(Lit::Int(i64::from(*index))), Ty::int()),
                ];
                value.kind = K::Prim { op: Prim::DataPeek, args };
                remove_drops(body, *local);
                owners.insert(*local, owner);
            }
        }
        walk(db, body, shapes, owners);
    }
    walk(db, body, shapes, &mut FxHashMap::default());
}

#[derive(Clone, Copy)]
struct State {
    parent_alive: bool,
    slot_live: bool,
    /// A field that may contain resources retains its exact release order
    /// relative to siblings, even within an otherwise consecutive drop chain.
    strict: bool,
}

/// Checks evaluation order, including both arms. A consumed owner invalidates
/// later slot inspections. A trailing drop chain has no intervening operation
/// that can observe the redundant reference's lifetime.
fn inspect(
    db: &dyn Db,
    e: &CExpr,
    slot: LocalId,
    parent: LocalId,
    state: &mut State,
    budget: &mut usize,
) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    if !state.parent_alive && state.slot_live && (state.strict || !matches!(e.kind, K::Drop { .. }))
    {
        return false;
    }
    match &e.kind {
        K::Local(local) => {
            if *local == slot {
                return false;
            }
            if *local == parent {
                state.parent_alive = false;
            }
            true
        }
        K::DataTag { base, .. } | K::DataField { base, .. } if matches!(base.kind, K::Local(local) if local == slot) => {
            state.parent_alive && state.slot_live
        }
        K::Dup { local, body } => *local != slot && inspect(db, body, slot, parent, state, budget),
        K::Drop { local, body } => {
            if *local == slot {
                state.slot_live = false;
            }
            if *local == parent {
                state.parent_alive = false;
            }
            inspect(db, body, slot, parent, state, budget)
        }
        K::Let { value, body, .. }
        | K::Reset { value, body, .. }
        | K::LetMany { value, body, .. } => {
            inspect(db, value, slot, parent, state, budget)
                && inspect(db, body, slot, parent, state, budget)
        }
        K::If { cond, then, els } => {
            if !inspect(db, cond, slot, parent, state, budget) {
                return false;
            }
            let mut left = *state;
            let mut right = *state;
            let ok = inspect(db, then, slot, parent, &mut left, budget)
                && inspect(db, els, slot, parent, &mut right, budget);
            state.parent_alive = left.parent_alive && right.parent_alive;
            state.slot_live = left.slot_live || right.slot_live;
            ok
        }
        K::MakeClosure { captures, .. } => {
            if captures.contains(&slot) {
                return false;
            }
            if captures.contains(&parent) {
                state.parent_alive = false;
            }
            true
        }
        K::Prim { op, args } => args.iter().enumerate().all(|(index, arg)| {
            let borrowed = op.borrows_argument(index, &args[0].ty);
            if borrowed && matches!(arg.kind, K::Local(local) if local == parent) {
                true
            } else if borrowed && matches!(arg.kind, K::Local(local) if local == slot) {
                state.parent_alive && state.slot_live
            } else {
                inspect(db, arg, slot, parent, state, budget)
            }
        }),
        K::App { func, args, .. } => {
            let borrowed = if let K::Global(def) = func.kind {
                db.source_file(def.file)
                    .map(|file| crate::borrow_signature(db, file, def.name))
                    .filter(|sig| sig.exploitable_at(args.len()))
            } else {
                None
            };
            let mut lends_slot = false;
            let valid = inspect(db, func, slot, parent, state, budget)
                && args.iter().enumerate().all(|(index, arg)| {
                    if borrowed.as_ref().is_some_and(|sig| sig.is_borrowed(index)) {
                        if matches!(arg.kind, K::Local(local) if local == slot) {
                            lends_slot = true;
                            return state.parent_alive && state.slot_live;
                        }
                        if matches!(arg.kind, K::Local(local) if local == parent) {
                            return true;
                        }
                    }
                    inspect(db, arg, slot, parent, state, budget)
                });
            valid && (!lends_slot || state.parent_alive)
        }
        K::MakeData { args, .. }
        | K::Foreign { args, .. }
        | K::Recur { args }
        | K::Spread { components: args } => {
            args.iter().all(|arg| inspect(db, arg, slot, parent, state, budget))
        }
        K::DataTag { base, .. } | K::DataField { base, .. } | K::HoleClose { base, .. } => {
            inspect(db, base, slot, parent, state, budget)
        }
        K::FreeReuse { body, .. } | K::HoleStart { body, .. } => {
            inspect(db, body, slot, parent, state, budget)
        }
        K::HoleFill { cell, .. } => inspect(db, cell, slot, parent, state, budget),
        K::Join { .. } => false,
        K::Lit(_) | K::Global(_) | K::Error => true,
    }
}

fn remove_drops(e: &mut CExpr, slot: LocalId) {
    if matches!(e.kind, K::Drop { local, .. } if local == slot) {
        let K::Drop { body, .. } = std::mem::replace(&mut e.kind, K::Error) else { unreachable!() };
        *e = *body;
    }
    children(e, &mut |child| remove_drops(child, slot));
}

/// Visits each immediate subexpression in evaluation order.
pub(crate) fn children(e: &mut CExpr, f: &mut impl FnMut(&mut CExpr)) {
    match &mut e.kind {
        K::Prim { args, .. }
        | K::Foreign { args, .. }
        | K::MakeData { args, .. }
        | K::Recur { args }
        | K::Spread { components: args } => args.iter_mut().for_each(f),
        K::App { func, args, .. } => {
            f(func);
            args.iter_mut().for_each(f);
        }
        K::Let { value, body, .. }
        | K::LetMany { value, body, .. }
        | K::Reset { value, body, .. } => {
            f(value);
            f(body);
        }
        K::If { cond, then, els } => {
            f(cond);
            f(then);
            f(els);
        }
        K::DataTag { base, .. } | K::DataField { base, .. } | K::HoleClose { base, .. } => f(base),
        K::FreeReuse { body, .. }
        | K::Dup { body, .. }
        | K::Drop { body, .. }
        | K::Join { body, .. }
        | K::HoleStart { body, .. } => f(body),
        K::HoleFill { cell, .. } => f(cell),
        K::Lit(_) | K::Local(_) | K::Global(_) | K::MakeClosure { .. } | K::Error => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fai_core::ir::{CoreFn, Lit, LoweredDef};
    use fai_resolve::DefId;
    use fai_syntax::Symbol;
    use fai_types::Ty;

    fn discarded_after_parent(field_ty: Ty) -> CExpr {
        let parent = LocalId::from_index(0);
        let field = LocalId::from_index(1);
        let value = CExpr::new(
            K::DataField {
                base: Box::new(CExpr::new(K::Local(parent), Ty::Tuple(vec![field_ty.clone()]))),
                index: FieldIndex::Const(0),
                scalar: false,
                niche: None,
            },
            field_ty,
        );
        CExpr::new(
            K::Let {
                local: field,
                value: Box::new(value),
                body: Box::new(crate::drop_(
                    parent,
                    crate::drop_(field, CExpr::new(K::Lit(Lit::Unit), Ty::Unit)),
                )),
            },
            Ty::Unit,
        )
    }

    fn borrow_one_field(body: &mut CExpr) {
        let db = fai_db::FaiDatabase::new();
        borrow_fields(
            &db,
            body,
            &[(
                LocalId::from_index(0),
                DataShape {
                    max_tag: 0,
                    max_fields: 1,
                    scalars: 0,
                    resource_free: false,
                    boxed_tag: Some(0),
                    immediate_tag: None,
                    always_boxed: true,
                },
            )],
        );
    }

    #[test]
    fn a_resource_free_field_can_finish_in_its_owners_drop_chain() {
        let mut body = discarded_after_parent(Ty::Con(Con::String));
        borrow_one_field(&mut body);
        let K::Let { value, body, .. } = body.kind else { panic!("expected projection") };
        assert!(matches!(value.kind, K::Prim { op: Prim::DataPeek, .. }));
        assert_eq!(
            *body,
            crate::drop_(LocalId::from_index(0), CExpr::new(K::Lit(Lit::Unit), Ty::Unit))
        );
    }

    #[test]
    fn a_function_field_keeps_its_original_finalization_position() {
        let original = discarded_after_parent(Ty::arrow(Ty::Unit, Ty::Unit));
        let mut body = original.clone();
        borrow_one_field(&mut body);
        assert_eq!(body, original);
    }

    #[test]
    fn resource_free_fields_cannot_be_read_after_their_owner_dies() {
        let mut original = discarded_after_parent(Ty::Con(Con::String));
        let K::Let { body, .. } = &mut original.kind else { unreachable!() };
        **body = crate::drop_(
            LocalId::from_index(0),
            CExpr::new(
                K::Let {
                    local: LocalId::from_index(2),
                    value: Box::new(CExpr::new(
                        K::Prim {
                            op: Prim::StringLength,
                            args: vec![CExpr::new(
                                K::Local(LocalId::from_index(1)),
                                Ty::Con(Con::String),
                            )],
                        },
                        Ty::int(),
                    )),
                    body: Box::new(crate::drop_(
                        LocalId::from_index(1),
                        CExpr::new(K::Lit(Lit::Unit), Ty::Unit),
                    )),
                },
                Ty::Unit,
            ),
        );
        let mut body = original.clone();
        borrow_one_field(&mut body);
        assert_eq!(body, original);
    }

    fn lowered<'a>(source: &'a str, name: &'a str) -> fai_test_cases::Printed<'a> {
        let mut db = fai_db::FaiDatabase::new();
        fai_types::std_lib::load_std(&mut db);
        let id = db.add_source("M.fai".into(), source.into());
        let result = crate::rc(&db, db.source_file(id).unwrap(), Symbol::intern(name));
        let borrows = |def: DefId, count: usize| {
            let Some(file) = db.source_file(def.file) else { return vec![false; count] };
            let sig = crate::borrow_signature(&db, file, def.name);
            if sig.exploitable_at(count) { sig.0.clone() } else { vec![false; count] }
        };
        crate::check_rc(&result, &borrows).unwrap();
        fai_test_cases::program("ownership", source, name, ());
        fai_test_cases::Printed::new("slotAccess", source, name, fai_core::pretty_def(&result))
    }

    #[test]
    fn inspected_data_slot_is_borrowed_from_a_live_array() {
        let out = lowered(
            "module M\ntype Slot = | Empty | Full String\nlet probe i xs = match Array.unsafeGet i xs with | Empty -> Array.length xs + i | Full s -> String.length s + Array.length xs + i\n",
            "probe",
        );
        assert!(out.contains("arrayPeek"), "{out}");
    }

    #[test]
    fn an_escaping_data_slot_keeps_ownership() {
        let out = lowered(
            "module M\ntype Slot = | Empty | Full String\nfirst : Array Slot -> Slot\nlet first xs = Array.unsafeGet 0 xs\n",
            "first",
        );
        assert!(out.contains("arrayGet") && !out.contains("arrayPeek"), "{out}");
    }

    #[test]
    fn a_slot_used_after_array_update_keeps_ownership() {
        let out = lowered(
            "module M\ntype Slot = | Full String\nlet field slot = match slot with | Full s -> s\nlet update xs =\n  let old = Array.unsafeGet 0 xs\n  let changed = Array.unsafeSet 0 (Full \"new\") xs\n  (field old, changed)\n",
            "update",
        );
        assert!(out.contains("arrayGet"), "{out}");
    }

    #[test]
    fn an_unknown_element_representation_is_not_borrowed() {
        let out =
            lowered("module M\nlet probe xs = (Array.unsafeGet 0 xs, Array.length xs)\n", "probe");
        assert!(!out.contains("arrayPeek"), "{out}");
    }

    #[test]
    fn discarded_field_of_a_borrowed_slot_needs_no_owner() {
        let out = lowered(
            "module M\ntype Slot 'a 'b = | Full 'a 'b\nlet probe i xs = match Array.unsafeGet i xs with | Full k v -> (k, xs)\n",
            "probe",
        );
        assert!(out.contains("arrayPeek") && out.contains("(field 0"), "{out}");
        assert!(!out.contains("(field 1"), "{out}");
    }

    #[test]
    fn used_field_of_a_borrowed_slot_keeps_its_owner() {
        let out = lowered(
            "module M\ntype Slot 'a 'b = | Full 'a 'b\nlet probe i xs = match Array.unsafeGet i xs with | Full k v -> (v, xs)\n",
            "probe",
        );
        assert!(out.contains("(field 1"), "{out}");
    }

    #[test]
    fn releasing_the_parent_before_the_field_keeps_release_order() {
        let out = lowered(
            "module M\ntype Slot 'a 'b = | Full 'a 'b\nlet probe slot = match slot with | Full k v -> Some k\n",
            "probe",
        );
        assert!(out.contains("(field 1"), "{out}");
    }

    #[test]
    fn compared_uniform_field_borrows_its_arrays_owner() {
        let out = lowered(
            "module M\ntype Slot 'a = | Full 'a String\nlet probe key i xs = match Array.unsafeGet i xs with | Full stored _ -> if stored = key then Array.length xs else 0\n",
            "probe",
        );
        assert!(out.contains("arrayPeek") && out.contains("dataPeek"), "{out}");
    }

    #[test]
    fn a_field_can_be_lent_to_a_known_borrowing_call() {
        let out = lowered(
            "module M\nlet read n text = if n <= 0 then String.length text else read (n - 1) text\npublic use : (String * Int) -> (Int * (String * Int))\nlet use pair =\n  let (text, _) = pair\n  let size = read 0 text\n  (size, pair)\n",
            "use",
        );
        assert!(out.contains("dataPeek"), "{out}");
    }

    #[test]
    fn an_owned_argument_after_a_borrowed_field_keeps_the_field_owned() {
        let out = lowered(
            "module M\nlet useBoth n text pair = if n <= 0 then (String.length text, pair) else useBoth (n - 1) text pair\npublic use : (String * Int) -> (Int * (String * Int))\nlet use pair =\n  let (text, _) = pair\n  useBoth 0 text pair\n",
            "use",
        );
        assert!(!out.contains("dataPeek"), "{out}");
    }

    #[test]
    fn an_owned_argument_before_a_borrowed_field_keeps_the_field_owned() {
        let out = lowered(
            "module M\nlet useBoth n pair text = if n <= 0 then (String.length text, pair) else useBoth (n - 1) pair text\npublic use : (String * Int) -> (Int * (String * Int))\nlet use pair =\n  let (text, _) = pair\n  useBoth 0 pair text\n",
            "use",
        );
        assert!(!out.contains("dataPeek"), "{out}");
    }

    #[test]
    fn field_used_after_array_update_keeps_ownership() {
        let out = lowered(
            "module M\ntype Slot 'a = | Full 'a String\nlet probe key xs =\n  let Full stored _ = Array.unsafeGet 0 xs\n  let changed = Array.unsafeSet 0 (Full key \"new\") xs\n  (stored = key, changed)\n",
            "probe",
        );
        assert!(!out.contains("dataPeek"), "{out}");
    }

    #[test]
    fn captured_field_keeps_ownership() {
        let out = lowered(
            "module M\ntype Slot 'a = | Full 'a\nlet probe xs =\n  let Full stored = Array.unsafeGet 0 xs\n  (fun key -> stored = key, xs)\n",
            "probe",
        );
        assert!(!out.contains("dataPeek"), "{out}");
    }

    #[test]
    fn generic_tuple_fields_keep_their_possible_scalar_conversion() {
        let out = lowered(
            "module M\nlet probe key pair = match pair with | (stored, _) -> (stored = key, pair)\n",
            "probe",
        );
        assert!(!out.contains("dataPeek"), "{out}");
    }

    #[test]
    fn niche_option_field_keeps_ownership_for_its_conversion() {
        let out = lowered(
            "module M\ntype Holder = | Holder (Option String)\nlet probe holder =\n  let Holder value = holder\n  let size = match value with | None -> 0 | Some text -> String.length text\n  (size, holder)\n",
            "probe",
        );
        assert!(!out.contains("dataPeek"), "{out}");
    }

    #[test]
    fn nested_borrowed_fields_follow_the_ultimate_array_owner() {
        let out = lowered(
            "module M\ntype Key 'a = | Key 'a\ntype Slot 'a = | Full (Key 'a)\nlet probe key xs =\n  let Full (Key stored) = Array.unsafeGet 0 xs\n  let changed = Array.unsafeSet 0 (Full (Key key)) xs\n  (stored = key, changed)\n",
            "probe",
        );
        assert!(out.contains("(field 0"), "{out}");
    }

    fn invalid_peek(body: CExpr) -> LoweredDef {
        let array = LocalId::from_index(0);
        let slot = LocalId::from_index(1);
        let value = CExpr::new(
            K::Prim {
                op: Prim::ArrayPeek,
                args: vec![
                    CExpr::new(K::Local(array), Ty::array(Ty::Tuple(vec![Ty::bool()]))),
                    CExpr::new(K::Lit(Lit::Int(0)), Ty::int()),
                ],
            },
            Ty::Tuple(vec![Ty::bool()]),
        );
        LoweredDef {
            def: DefId::new(fai_span::SourceId::new(0), Symbol::intern("invalid")),
            fns: vec![CoreFn {
                params: vec![array],
                captures: Vec::new(),
                body: CExpr::new(
                    K::Let { local: slot, value: Box::new(value), body: Box::new(body) },
                    Ty::int(),
                ),
            }],
            entry_borrowed: Vec::new(),
            reuse_entry: None,
            entry_spread_params: Vec::new(),
            data_shapes: Vec::new(),
        }
    }

    #[test]
    fn verifier_rejects_peeking_after_the_array_dies() {
        let body = CExpr::new(
            K::Drop {
                local: LocalId::from_index(0),
                body: Box::new(CExpr::new(
                    K::DataTag {
                        base: Box::new(CExpr::new(K::Local(LocalId::from_index(1)), Ty::Error)),
                        niche: None,
                    },
                    Ty::int(),
                )),
            },
            Ty::int(),
        );
        let error = crate::check_rc(&invalid_peek(body), &|_, _| Vec::new()).unwrap_err();
        assert!(error.contains("borrow of released"), "{error}");
    }

    #[test]
    fn verifier_rejects_transferring_a_borrowed_slot() {
        let body = CExpr::new(K::Local(LocalId::from_index(1)), Ty::Error);
        let error = crate::check_rc(&invalid_peek(body), &|_, _| Vec::new()).unwrap_err();
        assert!(error.contains("consumption of borrowed slot"), "{error}");
    }

    #[test]
    fn verifier_tracks_borrowed_fields_through_their_borrowed_parent() {
        let field = LocalId::from_index(2);
        let peek = CExpr::new(
            K::Prim {
                op: Prim::DataPeek,
                args: vec![
                    CExpr::new(K::Local(LocalId::from_index(1)), Ty::Error),
                    CExpr::new(K::Lit(Lit::Int(0)), Ty::int()),
                ],
            },
            Ty::Con(Con::String),
        );
        let body = CExpr::new(
            K::Let {
                local: field,
                value: Box::new(peek),
                body: Box::new(CExpr::new(
                    K::Drop {
                        local: LocalId::from_index(0),
                        body: Box::new(CExpr::new(
                            K::Prim {
                                op: Prim::StringLength,
                                args: vec![CExpr::new(K::Local(field), Ty::Con(Con::String))],
                            },
                            Ty::int(),
                        )),
                    },
                    Ty::int(),
                )),
            },
            Ty::int(),
        );
        let error = crate::check_rc(&invalid_peek(body), &|_, _| Vec::new()).unwrap_err();
        assert!(error.contains("borrow of released"), "{error}");
    }
}
