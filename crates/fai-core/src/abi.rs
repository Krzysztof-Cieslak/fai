//! The native calling-convention shape ([`FnAbi`]) of a definition.
//!
//! [`abi`] derives a definition's [`FnAbi`] from its **declared-or-inferred type
//! signature** and its syntactic source-parameter count — both body-edit-stable,
//! so a caller's compiled object (and the SROA rewrite that marshals a call)
//! depends on a callee's *signature*, never its body (the codegen firewall). It is
//! the single source of truth shared by the SROA pass (`fai-rc`), the reference
//! counter, and code generation (the driver threads it in as `signature_of`).

use std::sync::Arc;

use fai_db::{Db, SourceFile};
use fai_resolve::{DefId, module_defs};
use fai_syntax::Symbol;
use fai_syntax::ast::ItemKind;
use fai_types::SignatureKey;

use crate::ir::{FnAbi, Repr};
use crate::niche::niche_scheme;
use crate::resources::plain_result_value;

/// `name`'s native calling-convention shape (see [`FnAbi`]). Tracked so its
/// memoization boundary keeps a dependent's recompute independent of unrelated
/// edits (a callee body edit that does not change its signature does not ripple).
/// A synthesized function gets its explicit ABI from its owning transformation,
/// so ownership lowering and native emission agree on spread arguments/results.
pub fn abi(db: &dyn Db, file: SourceFile, name: Symbol) -> Arc<FnAbi> {
    definition_abi(db, SignatureKey::local(db, file, name))
}

#[salsa::tracked]
fn definition_abi<'db>(db: &'db dyn Db, key: SignatureKey<'db>) -> Arc<FnAbi> {
    let file = key.file(db);
    let name = key.name(db);
    if let Some((owner, _)) =
        name.as_str().strip_prefix("fuse#").and_then(|rest| rest.rsplit_once('#'))
    {
        return crate::fuse_def(db, file, Symbol::intern(owner))
            .loops
            .iter()
            .find(|function| function.lowered.def.name == name)
            .map_or_else(|| Arc::new(FnAbi::default()), |function| Arc::new(function.abi.clone()));
    }
    let def = DefId::new(file.source(db), name);
    let Some(scheme) = crate::representation::definition_scheme(db, def) else {
        return Arc::new(FnAbi::default());
    };
    // A niche `Option` (and a spread float aggregate) parameter/result is carried
    // wrapper-free / exploded across a direct call.
    let niche = |ty: &fai_types::Ty| niche_scheme(db, ty);
    let arity = source_param_count(db, file, name);
    let mut abi = FnAbi::from_scheme(&scheme, arity, &niche);
    let parsed = fai_syntax::parse(db, file);
    let foreign = module_defs(db, file).get(name).is_some_and(|definition| {
        matches!(parsed.module.items[definition.binding.index()].kind, ItemKind::Foreign { .. })
    });
    let mut result = &scheme.ty;
    for _ in 0..arity {
        if let fai_types::Ty::Arrow(_, next, _) = result {
            result = next;
        }
    }
    if abi.register_abi && !foreign && scheme.vars.is_empty() && scheme.row_vars.is_empty() {
        if let Some(widths) = tagged_result_layout(db, result) {
            abi.ret = Repr::TaggedResult(widths);
        } else if owned_pair(db, result, &scheme.ty, arity) {
            abi.ret = Repr::Spread(vec![Repr::Uniform; 2]);
        }
    }
    Arc::new(controlled(db, abi))
}

pub(crate) fn controlled(db: &dyn Db, mut abi: FnAbi) -> FnAbi {
    if fai_db::allocation_control(db) == fai_db::AllocationControl::NoScalarReplacement {
        for repr in abi.params.iter_mut().chain(std::iter::once(&mut abi.ret)) {
            if matches!(repr, Repr::Spread(_) | Repr::TaggedResult(_)) {
                *repr = crate::ir::Repr::Uniform;
            }
        }
    }
    abi
}

/// The two payload types of Prelude's Result, recognized by declaration identity.
#[must_use]
pub fn result_payloads(db: &dyn Db, ty: &fai_types::Ty) -> Option<[fai_types::Ty; 2]> {
    use fai_types::Ty;
    let Ty::App(head, error) = ty else { return None };
    let Ty::App(head, value) = head.as_ref() else { return None };
    let Ty::Adt(adt) = head.as_ref() else { return None };
    let prelude = fai_resolve::prelude_source(db)?;
    (adt.file == prelude && adt.name == Symbol::intern("Result"))
        .then(|| [(**value).clone(), (**error).clone()])
}

/// A pair of independently owned uniform words. Keep scalar and generic
/// conventions separate, including the existing raw Int/state convention.
fn owned_pair(
    db: &dyn Db,
    ty: &fai_types::Ty,
    mut signature: &fai_types::Ty,
    arity: usize,
) -> bool {
    use fai_types::{Con, Ty};
    if !cfg!(any(target_arch = "aarch64", all(target_arch = "x86_64", not(target_os = "windows"))))
    {
        return false;
    }
    let Ty::Tuple(fields) = ty else { return false };
    if fields.len() != 2
        || !fields.iter().all(|field| {
            matches!(
                field,
                Ty::Con(Con::String | Con::Bytes) | Ty::App(..) | Ty::Tuple(_) | Ty::Record(_)
            )
        })
    {
        return false;
    }
    // A matching input can be transferred intact or rebuilt in its own
    // storage. Splitting it would forfeit reuse at a uniform return boundary.
    for _ in 0..arity {
        let Ty::Arrow(input, next, _) = signature else { return false };
        if input.as_ref() == ty {
            return false;
        }
        signature = next;
    }
    plain_result_value(Some(db), ty)
}

/// Local tuples can be split without crossing a call boundary. Keep niche
/// field conversions explicit unless a return layout supplies the transport.
#[must_use]
pub fn result_tuple(ty: &fai_types::Ty) -> bool {
    matches!(ty, fai_types::Ty::Tuple(_))
        && aggregate_width(ty).is_some()
        && plain_result_value(None, ty)
}

/// Width of a flat, resource-free Result payload.
#[must_use]
pub fn result_aggregate_width(db: &dyn Db, ty: &fai_types::Ty) -> Option<u8> {
    aggregate_width(ty).filter(|_| plain_result_value(Some(db), ty))
}

/// Width of a flat Result payload. Record fields are already
/// sorted in physical order. A raw Float slot cannot travel as an owned word.
fn aggregate_width(ty: &fai_types::Ty) -> Option<u8> {
    use fai_types::{Con, RowEnd, Ty};
    let uniform = |field: &Ty| *field != Ty::Con(Con::Float);
    let n = match ty {
        Ty::Tuple(fields) if (2..=7).contains(&fields.len()) && fields.iter().all(uniform) => {
            fields.len()
        }
        Ty::Record(row)
            if row.tail == RowEnd::Closed
                && (2..=7).contains(&row.fields.len())
                && row.fields.iter().all(|(_, field)| uniform(field)) =>
        {
            row.fields.len()
        }
        _ => return None,
    };
    Some(n as u8)
}

/// A bounded Result return layout. Float payloads retain their scalar-slot box.
#[must_use]
pub fn tagged_result_layout(db: &dyn Db, ty: &fai_types::Ty) -> Option<[u8; 2]> {
    use fai_types::{Con, Ty};
    if !cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        return None;
    }
    let payloads = result_payloads(db, ty)?;
    if !payloads.iter().all(|ty| plain_result_value(Some(db), ty)) {
        return None;
    }
    if payloads.iter().any(|t| matches!(t, Ty::Con(Con::Float) | Ty::Var(_) | Ty::Error)) {
        return None;
    }
    Some(payloads.map(|ty| aggregate_width(&ty).unwrap_or(0)))
}

/// `name`'s ABI located by [`DefId`], or the default (uniform) ABI for a
/// definition with no source file (a synthetic combined loop).
#[must_use]
pub fn abi_of(db: &dyn Db, def: DefId) -> Arc<FnAbi> {
    db.source_file(def.file).map_or_else(|| Arc::new(FnAbi::default()), |f| abi(db, f, def.name))
}

/// The source arity of a binding, or the expanded declared arity of a foreign
/// function. Shared with the driver so aliases cannot give conflicting ABIs.
#[must_use]
pub fn source_param_count(db: &dyn Db, file: SourceFile, name: Symbol) -> usize {
    let parsed = fai_syntax::parse(db, file);
    module_defs(db, file)
        .get(name)
        .and_then(|d| match &parsed.module.items[d.binding.index()].kind {
            ItemKind::Binding { params, .. } => Some(params.len()),
            // A `foreign` decl has no parameter patterns; its parameter count is
            // the arrow arity of its declared type.
            ItemKind::Foreign { .. } => Some(foreign_signature(db, file, name).0.len()),
            _ => None,
        })
        .unwrap_or(0)
}

/// Argument/result types of a foreign's fully expanded declared signature.
pub(crate) fn foreign_signature(
    db: &dyn Db,
    file: SourceFile,
    name: Symbol,
) -> (Vec<fai_types::Ty>, fai_types::Ty) {
    let Some(scheme) =
        crate::representation::definition_scheme(db, DefId::new(file.source(db), name))
    else {
        return (Vec::new(), fai_types::Ty::Error);
    };
    let mut parameters = Vec::new();
    let mut result = &scheme.ty;
    while let fai_types::Ty::Arrow(from, to, _) = result {
        parameters.push((**from).clone());
        result = to;
    }
    (parameters, result.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Repr;
    use fai_types::{Scheme, Ty, TyVarId};

    fn source_result_shape(source: &str) -> Option<[u8; 2]> {
        source_abi(source).tagged_result()
    }

    fn source_abi(source: &str) -> Arc<FnAbi> {
        let mut db = fai_db::FaiDatabase::new();
        fai_types::std_lib::load_std(&mut db);
        let id = db.add_source("M.fai".into(), source.into());
        let result = abi(&db, db.source_file(id).unwrap(), Symbol::intern("make"));
        let reply = fai_test_cases::value("abi", source, "make", (*result).clone());
        // The wrapper must reconstruct the source result from every possible
        // native return path, even if this particular body always returns Ok.
        fai_test_cases::program("valueBridge", source, "make", result.as_ref());
        Arc::new(reply)
    }

    #[test]
    fn an_owned_pair_can_return_two_uniform_words() {
        let pair = source_abi(
            "module M\npublic make : String -> String * Option String\nlet make s = (s, Some s)\n",
        );
        let supported = cfg!(any(
            target_arch = "aarch64",
            all(target_arch = "x86_64", not(target_os = "windows"))
        ));
        let expected = if supported { Repr::Spread(vec![Repr::Uniform; 2]) } else { Repr::Uniform };
        assert_eq!(pair.ret, expected);
        assert_eq!(pair.params, [Repr::Uniform]);
    }

    #[test]
    fn an_owned_pair_must_not_split_a_resource_inside_an_option() {
        let pair = source_abi(
            "module M\npublic make : Reader -> String * Option Reader\nlet make r = (\"file\", Some r)\n",
        );
        assert_eq!(pair.ret, Repr::Uniform);
    }

    #[test]
    fn generic_pairs_keep_the_uniform_boundary() {
        let pair = source_abi(
            "module M\npublic make : 'a -> String * List 'a\nlet make x = (\"value\", [x])\n",
        );
        assert_eq!(pair.ret, Repr::Uniform);
    }

    #[test]
    fn an_input_pair_can_still_supply_the_return_cell() {
        let pair = source_abi(
            "module M\npublic make : Bool -> String * String -> String * String\nlet make b pair = if b then pair else (\"x\", \"y\")\n",
        );
        assert_eq!(pair.ret, Repr::Uniform);
    }

    #[test]
    fn a_user_option_is_not_evidence_of_resource_freedom() {
        let pair = source_abi(
            "module M\ntype Option 'a = | Stored 'a Reader\nlet make r = (\"file\", Stored 1 r)\n",
        );
        assert_eq!(pair.ret, Repr::Uniform);
    }

    #[test]
    fn concrete_union_payloads_travel_as_owned_words() {
        assert_eq!(
            source_result_shape(
                "module M\ntype Value = | Empty | Number Int | Pair Value Value\ntype Reason = | Missing | Bad (Option String)\nmake : Value -> Result Value Reason\nlet make v = Ok v\n"
            ),
            Some([0, 0])
        );
    }

    #[test]
    fn unions_inside_result_tuples_keep_independent_owners() {
        assert_eq!(
            source_result_shape(
                "module M\ntype Token = | Eof | Literal Float | Word String\nmake : Token -> Result (Token * List Token) String\nlet make v = Ok (v, [v])\n"
            ),
            Some([2, 0])
        );
    }

    #[test]
    fn a_recursive_back_edge_does_not_hide_an_unused_resource_variant() {
        assert_eq!(
            source_result_shape(
                "module M\ntype A = | Empty | More B\ntype B = | Back A | Open (Option Reader)\nmake : Int -> Result Int A\nlet make n = Ok n\n"
            ),
            None
        );
    }

    #[test]
    fn opaque_application_data_keeps_its_nominal_payload() {
        assert_eq!(
            source_result_shape(
                "module M\npublic opaque type Handle = | Storage Int\nmake : Int -> Result Handle String\nlet make n = Ok (Storage n)\n"
            ),
            Some([0, 0])
        );
    }

    #[test]
    fn an_opaque_application_union_cannot_hide_a_resource() {
        assert_eq!(
            source_result_shape(
                "module M\npublic opaque type T = | Value Int | Hidden Reader\nmake : Int -> Result T String\nlet make n = Ok (Value n)\n"
            ),
            None
        );
    }

    #[test]
    fn a_native_handle_placeholder_is_not_a_data_constructor() {
        assert_eq!(
            source_result_shape(
                "module M\nmake : Connection -> Result Connection String\nlet make c = Ok c\n"
            ),
            None
        );
    }

    #[test]
    fn an_opaque_record_payload_with_a_callback_keeps_its_wrapper() {
        assert_eq!(
            source_result_shape(
                "module M\npublic opaque type T = | T { run : Unit -> Unit }\nmake : T -> Result T String\nlet make t = Ok t\n"
            ),
            None
        );
    }

    #[test]
    fn ordinary_opaque_calendar_data_follows_the_checked_field_walk() {
        assert_eq!(
            source_result_shape(
                "module M\nmake : LocalDateTime -> Result LocalDateTime String\nlet make t = Ok t\n"
            ),
            Some([0, 0])
        );
    }

    #[test]
    fn an_opaque_value_inside_a_product_remains_a_single_word() {
        assert_eq!(
            source_result_shape(
                "module M\nmake : Url -> Headers -> Result (Url * Headers * String) String\nlet make u h = Ok (u, h, \"ok\")\n"
            ),
            Some([3, 0])
        );
    }

    #[test]
    fn union_methods_can_capture_resources() {
        assert_eq!(
            source_result_shape(
                "module M\ntype Job = | Closed | Run (Unit -> Int)\nmake : Int -> Result Job String\nlet make _ = Ok Closed\n"
            ),
            None
        );
    }

    #[test]
    fn only_concrete_nonparametric_unions_extend_result_layouts() {
        assert_eq!(
            source_result_shape(
                "module M\ntype Token 'a = | Literal 'a\nmake : Int -> Result (Token Int) String\nlet make n = Ok (Literal n)\n"
            ),
            None
        );
    }

    #[test]
    fn wide_nullary_unions_also_spend_the_type_walk_budget() {
        let ctors = (0..256).map(|i| format!("| Case{i}")).collect::<Vec<_>>().join(" ");
        let src = format!(
            "module M\ntype Code = {ctors}\nmake : Code -> Result Code String\nlet make v = Ok v\n"
        );
        assert_eq!(source_result_shape(&src), None);
    }

    #[test]
    fn both_arms_can_return_closed_record_fields() {
        assert_eq!(
            source_result_shape(
                "module M\ntype A = { x : Int, y : String, z : Bytes }\ntype B = { code : Int, text : String }\nmake : A -> Result A B\nlet make r = Ok r\n"
            ),
            Some([3, 2])
        );
    }

    #[test]
    fn option_fields_in_a_result_tuple_use_owned_uniform_slots() {
        assert_eq!(
            source_result_shape(
                "module M\npublic make : String -> Result (Option String * String) String\nlet make s = Ok (Some s, s)\n"
            ),
            Some([2, 0])
        );
    }

    #[test]
    fn a_record_with_a_raw_float_slot_stays_intact() {
        assert_eq!(
            source_result_shape(
                "module M\ntype R = { x : Float, y : String }\nmake : R -> Result R String\nlet make r = Ok r\n"
            ),
            Some([0, 0])
        );
    }

    #[test]
    fn an_optional_record_resource_keeps_the_whole_result_boxed() {
        assert_eq!(
            source_result_shape(
                "module M\ntype R = { owner : Option Reader, y : String }\nmake : R -> Result R String\nlet make r = Ok r\n"
            ),
            None
        );
    }

    #[test]
    fn large_resource_free_types_have_bounded_eligibility_work() {
        assert!(!plain_result_value(None, &Ty::Tuple(vec![Ty::int(); 256])));
    }

    #[test]
    fn resource_bearing_results_stay_boxed() {
        assert_eq!(
            source_result_shape(
                "module M\npublic make : Channel Int -> Result (Channel Int * String) String\nlet make channel = Ok (channel, \"label\")\n"
            ),
            None
        );
    }

    #[test]
    fn resources_nested_in_collections_keep_the_result_boxed() {
        assert_eq!(
            source_result_shape(
                "module M\npublic make : List Reader -> Result (List Reader) String\nlet make readers = Ok readers\n"
            ),
            None
        );
    }

    #[test]
    fn functions_may_capture_resources_so_the_result_stays_boxed() {
        assert_eq!(
            source_result_shape(
                "module M\npublic make : (Int -> Int) -> Result (Int -> Int) String\nlet make f = Ok f\n"
            ),
            None
        );
    }

    #[test]
    fn generic_result_signatures_keep_the_uniform_result() {
        assert_eq!(
            source_result_shape(
                "module M\npublic make : 'a -> Result 'a String\nlet make value = Ok value\n"
            ),
            None
        );
    }

    #[test]
    fn direct_float_result_payloads_keep_the_scalar_slot_representation() {
        assert_eq!(
            source_result_shape(
                "module M\npublic make : Float -> Result Float String\nlet make value = Ok value\n"
            ),
            None
        );
    }

    #[test]
    fn tuples_beyond_the_return_budget_stay_intact() {
        assert_eq!(
            source_result_shape(
                "module M\npublic make : Int -> Result (Int * Int * Int * Int * Int * Int * Int * Int) String\nlet make n = Ok (n, n, n, n, n, n, n, n)\n"
            ),
            Some([0, 0])
        );
    }

    #[test]
    fn result_layout_uses_the_prelude_declaration_identity() {
        let mut db = fai_db::FaiDatabase::new();
        fai_types::std_lib::load_std(&mut db);
        let id = db.add_source(
            "M.fai".into(),
            "module M\ntype Result 'a 'b = | Left 'a | Right 'b\nlet value n = Left n\n".into(),
        );
        let local = Ty::App(
            std::sync::Arc::new(Ty::App(
                std::sync::Arc::new(Ty::Adt(fai_resolve::AdtRef {
                    file: id,
                    name: Symbol::intern("Result"),
                })),
                std::sync::Arc::new(Ty::int()),
            )),
            std::sync::Arc::new(Ty::Con(fai_types::Con::String)),
        );
        assert_eq!(tagged_result_layout(&db, &local), None);
    }

    #[test]
    fn integer_and_array_results_use_only_supported_return_registers() {
        let result = Ty::Tuple(vec![Ty::int(), Ty::array(Ty::int())]);
        let abi = FnAbi::from_scheme(&Scheme::mono(Ty::arrow(Ty::int(), result)), 1, &|_| None);
        let supported = cfg!(any(
            target_arch = "aarch64",
            all(target_arch = "x86_64", not(target_os = "windows"))
        ));
        assert_eq!(
            abi.ret,
            if supported {
                Repr::Spread(vec![Repr::ScalarInt, Repr::Uniform])
            } else {
                Repr::Uniform
            }
        );
        assert_eq!(abi.params, [Repr::ScalarInt]);
    }

    #[test]
    fn unknown_state_representation_keeps_the_tuple_boxed() {
        let result = Ty::Tuple(vec![Ty::int(), Ty::Var(TyVarId(0))]);
        let abi = FnAbi::from_scheme(&Scheme::mono(Ty::arrow(Ty::int(), result)), 1, &|_| None);
        assert_eq!(abi.ret, Repr::Uniform);
    }

    #[test]
    fn a_float_state_keeps_the_mixed_tuple_boxed() {
        let result = Ty::Tuple(vec![Ty::int(), Ty::Con(fai_types::Con::Float)]);
        let abi = FnAbi::from_scheme(&Scheme::mono(Ty::arrow(Ty::int(), result)), 1, &|_| None);
        assert_eq!(abi.ret, Repr::Uniform);
    }
}
