//! Scalar replacement of fixed-shape aggregates at native boundaries.
//!
//! A **fixed-shape float aggregate** (FFA) — a tuple of all-`Float`, or a closed
//! record of all-`Float`, up to [`fai_core::ir::FFA_MAX_FIELDS`] fields (see
//! [`fai_core::ir::ffa_arity`]) — is held as its scalar `f64` components rather
//! than a heap cell, and crosses a direct call boundary in registers: an FFA
//! parameter occupies N consecutive `f64` registers and an FFA result is returned
//! via a Cranelift multi-result signature ([`fai_core::ir::Repr::Spread`]).
//! A supported `(Int, uniform state)` result likewise returns two components,
//! carrying a raw integer and one owned uniform value. Its parameters stay boxed;
//! normal reference counting retains and releases its state component.
//! A resource-free pair can also carry two independently owned uniform values.
//! Eligible Result returns carry a raw tag and uniform payload words. Small
//! resource-free tuples and records may occupy several words; other payloads remain intact.
//! The uniform words use marker types internally so inactive Unit slots and
//! active boxed values share the same conservative ownership protocol.
//!
//! This pass runs **after A-normal form and before reference counting**, so every
//! value is a named local and an FFA value's identity is one local. Per function
//! it rewrites:
//!
//! * a **spread parameter** into N component locals (recorded in
//!   [`fai_core::ir::LoweredDef::entry_spread_params`], which code generation binds
//!   to the incoming registers); the aggregate parameter slot is a dead anchor;
//! * a **construction** of an FFA (`MakeData`) into its component atoms (no cell);
//! * a **projection** of a tracked FFA into the component;
//! * a **spread-returning call** into a [`fai_core::ir::ExprKind::LetMany`] binding
//!   its result components;
//! * the **tail** of a spread-result function into a
//!   [`fai_core::ir::ExprKind::Spread`] (a multi-value return);
//! * a **spread call argument** into a [`fai_core::ir::ExprKind::Spread`].
//!
//! At a **boxed boundary** (a field of a non-FFA cell, a closure capture, a
//! uniform/`apply_n`/generic argument, a uniform-ABI return, a structural-op
//! operand) a tracked FFA is **reassembled** into the in-cell scalar-slot layout,
//! at most once per straight-line scope (cache-one). An FFA arriving **boxed** (a
//! generic call result, a CAF, a boxed parameter/capture, a field of a larger
//! cell) is left boxed and **exploded** with field loads only where a spread
//! boundary needs its components.
//!
//! Native lowering can loop an exactly returned self-call in a spread-result
//! entry by rebinding these component locals, without changing this ABI.

use std::sync::Arc;

use fai_core::abi::result_aggregate_width;
use fai_core::abi_of;
use fai_core::ir::{CExpr, ExprKind as K, FieldIndex, FnAbi, Lit, Prim, ffa_arity};
use fai_db::Db;
use fai_resolve::LocalId;
use fai_types::{Con, Ty};
use rustc_hash::FxHashMap;

/// One emitted binding: an ordinary `let`, or a `LetMany` destructuring a
/// spread-returning call's components.
enum Bind {
    Let(LocalId, CExpr),
    Many(Vec<LocalId>, CExpr),
}

/// The representation required at the end of an expression. A local merge
/// may need a different Result layout from the enclosing function.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Destination {
    Boxed,
    Aggregate(usize),
    Tagged([u8; 2]),
}

fn result_words(widths: [u8; 2]) -> usize {
    1 + usize::from(widths[0].max(widths[1]).max(1))
}

// Bound the extra scan before merging a local Result. Initializers and
// branch conditions are evaluated normally and do not enter the scan.
const BRANCH_BUDGET: usize = 64;

/// Rewrites one function's A-normal-form `body` for SROA, given its calling
/// convention `abi` (the entry's real ABI, or the uniform default for a lifted
/// lambda) and `params`. Returns the rewritten body and, per parameter, the
/// component locals of a spread parameter (`None` for an ordinary parameter; the
/// whole vector is empty when there are no spread parameters). `next` supplies
/// fresh local slots.
pub fn sroa_fn(
    db: &dyn Db,
    body: CExpr,
    abi: &FnAbi,
    params: &[LocalId],
    next: &mut usize,
) -> (CExpr, Vec<Option<Vec<LocalId>>>) {
    if fai_db::allocation_control(db) == fai_db::AllocationControl::NoScalarReplacement {
        return (body, Vec::new());
    }
    let mut cx = Sroa {
        db,
        comps: FxHashMap::default(),
        boxed: FxHashMap::default(),
        tagged: FxHashMap::default(),
        next,
    };
    let mut spread_params: Vec<Option<Vec<LocalId>>> = vec![None; params.len()];
    for (p, &param) in params.iter().enumerate() {
        if let Some(reprs) = abi.spread_param(p) {
            let locals: Vec<LocalId> = (0..reprs.len()).map(|_| cx.fresh()).collect();
            let atoms = locals.iter().map(|&l| local_f64(l)).collect();
            cx.comps.insert(param, Parts { ty: Ty::Tuple(vec![float_ty(); locals.len()]), atoms });
            spread_params[p] = Some(locals);
        }
    }
    let want = if let Some(widths) = abi.tagged_result() {
        Destination::Tagged(widths)
    } else if let Some(fields) = abi.spread_return() {
        Destination::Aggregate(fields.len())
    } else {
        Destination::Boxed
    };
    let body = cx.rewrite(body, want);
    let spread_params =
        if spread_params.iter().any(Option::is_some) { spread_params } else { Vec::new() };
    (body, spread_params)
}

struct Sroa<'a> {
    db: &'a dyn Db,
    /// Decomposed aggregate locals and their physical field order.
    comps: FxHashMap<LocalId, Parts>,
    /// Cache-one materialization within the current straight-line scope: a
    /// decomposed FFA local → the boxed local it was reassembled into.
    boxed: FxHashMap<LocalId, LocalId>,
    /// Logical Result locals whose tag and payload now live in components.
    tagged: FxHashMap<LocalId, Tagged>,
    next: &'a mut usize,
}

#[derive(Clone)]
struct Parts {
    // A tagged return uses uniform marker types for its transport slots. Keep
    // the logical record or tuple type for any later materialization.
    ty: Ty,
    atoms: Vec<CExpr>,
}

#[derive(Clone)]
struct Tagged {
    widths: [u8; 2],
    ty: Ty,
    components: Vec<CExpr>,
}

impl Sroa<'_> {
    fn fresh(&mut self) -> LocalId {
        let id = LocalId::from_index(*self.next);
        *self.next += 1;
        id
    }

    /// Rewrites `e`, passing the requested representation to every tail.
    fn rewrite(&mut self, e: CExpr, want: Destination) -> CExpr {
        let CExpr { kind, ty } = e;
        match kind {
            K::Let { local, value, body } => {
                let mut binds = Vec::new();
                if matches!(value.kind, K::If { .. })
                    && let Some(widths) = fai_core::abi::tagged_result_layout(self.db, &value.ty)
                {
                    let destination = Destination::Tagged(widths);
                    if want == destination
                        && matches!(body.kind, K::Local(v) if v == local)
                        && body.ty == value.ty
                    {
                        // Let the original branches return their components
                        // directly, retaining any self-call in tail position.
                        return self.rewrite(*value, want);
                    }
                    let mut budget = BRANCH_BUDGET;
                    if tests_tag(&body, local)
                        && self.component_branches(&value, widths, &mut budget)
                    {
                        let ty = value.ty.clone();
                        let n = result_words(widths);
                        let mut producer = self.rewrite(*value, destination);
                        producer.ty = tagged_transport(n);
                        let locals: Vec<_> = (0..n).map(|_| self.fresh()).collect();
                        let components = tagged_locals(&locals);
                        self.tagged.insert(local, Tagged { widths, ty, components });
                        binds.push(Bind::Many(locals, producer));
                        return wrap(binds, self.rewrite(*body, want));
                    }
                }
                if matches!(value.kind, K::MakeData { tag: 0 | 1, ref args, reuse: None, .. } if args.len() == 1)
                    && let Some(widths) = fai_core::abi::tagged_result_layout(self.db, &value.ty)
                {
                    let ty = value.ty.clone();
                    let components = self.tagged_components(*value, widths, &mut binds);
                    self.tagged.insert(local, Tagged { widths, ty, components });
                    let body = self.rewrite(*body, want);
                    return wrap(binds, body);
                }
                // Only extend splitting to records and niche-bearing tuples
                // when entering or leaving a flattened Result payload.
                let payload = matches!(value.ty, Ty::Record(_) | Ty::Tuple(_))
                    && (matches!(&value.kind, K::DataField { base, .. }
                        if matches!(base.kind, K::Local(v) if self.tagged.contains_key(&v)))
                        || self.wraps_in_result(local, &body));
                let value = self.rewrite_op(*value, &mut binds);
                self.classify(local, value, payload, &mut binds);
                let body = self.rewrite(*body, want);
                wrap(binds, body)
            }
            // A pre-existing `LetMany` would only arise from a re-run; pass through.
            K::LetMany { locals, value, body } => {
                let value = Box::new(self.rewrite(*value, Destination::Boxed));
                let body = Box::new(self.rewrite(*body, want));
                CExpr::new(K::LetMany { locals, value, body }, ty)
            }
            K::If { cond, then, els } => {
                let mut binds = Vec::new();
                let cond = Box::new(self.rewrite_atom(*cond, &mut binds));
                let then = Box::new(self.scoped(*then, want));
                let els = Box::new(self.scoped(*els, want));
                wrap(binds, CExpr::new(K::If { cond, then, els }, ty))
            }
            other => {
                let e = CExpr::new(other, ty);
                let mut binds = Vec::new();
                let t = self.rewrite_tail(e, want, &mut binds);
                wrap(binds, t)
            }
        }
    }

    /// Rewrites a branch (or other nested scope) with its own materialization cache
    /// (a branch's reassemblies stay confined to it; never allocate on a path that
    /// does not box).
    fn scoped(&mut self, e: CExpr, want: Destination) -> CExpr {
        let saved = std::mem::take(&mut self.boxed);
        let out = self.rewrite(e, want);
        self.boxed = saved;
        out
    }

    /// Restrict a local merge to branches that can provide the components
    /// themselves. In particular, do not unpack an existing boxed parameter
    /// or the result of an indirect call just to select between two owners.
    fn component_branches(&self, e: &CExpr, widths: [u8; 2], remaining: &mut usize) -> bool {
        if *remaining == 0 {
            return false;
        }
        *remaining -= 1;
        match &e.kind {
            K::If { then, els, .. } => {
                self.component_branches(then, widths, remaining)
                    && self.component_branches(els, widths, remaining)
            }
            K::Let { body, .. } => self.component_branches(body, widths, remaining),
            K::MakeData { tag: 0 | 1, args, reuse: None, niche: None, .. } => args.len() == 1,
            K::App { .. } | K::Prim { .. } => {
                self.result_call_layout(e) == Some(widths)
                    && self.spread_call_arity(e) == Some(result_words(widths))
            }
            K::Error => true,
            _ => false,
        }
    }

    fn wraps_in_result(&self, local: LocalId, body: &CExpr) -> bool {
        let next = match &body.kind {
            K::Let { value, .. } => value.as_ref(),
            _ => body,
        };
        matches!(&next.kind, K::MakeData { tag: 0 | 1, args, .. }
            if matches!(args.as_slice(), [CExpr { kind: K::Local(id), .. }] if *id == local)
                && fai_core::abi::tagged_result_layout(self.db, &next.ty).is_some())
    }

    /// Records a binding `let local = value` (already operand-rewritten): an FFA
    /// construction is decomposed (the cell elided), a spread-returning call binds
    /// its components, an alias of a decomposed FFA inherits its components, and
    /// anything else keeps its `let`.
    fn classify(&mut self, local: LocalId, value: CExpr, payload: bool, binds: &mut Vec<Bind>) {
        // An FFA construction: track its component atoms, drop the cell.
        if let K::MakeData { args, reuse: None, .. } = &value.kind
            && (ffa_arity(&value.ty).is_some()
                || fai_core::abi::result_tuple(&value.ty)
                || (payload && result_aggregate_width(self.db, &value.ty).is_some()))
        {
            self.comps.insert(local, Parts { ty: value.ty, atoms: args.clone() });
            return;
        }
        // A saturated spread-returning call: bind its result components.
        if let Some(n) = self.spread_call_arity(&value) {
            let locals: Vec<LocalId> = (0..n).map(|_| self.fresh()).collect();
            if let Some(widths) = self.result_call_layout(&value) {
                let ty = value.ty.clone();
                let components = tagged_locals(&locals);
                self.tagged.insert(local, Tagged { widths, ty, components });
                let mut value = value;
                value.ty = tagged_transport(n);
                binds.push(Bind::Many(locals, value));
                return;
            }
            let atoms = typed_components(&locals, &value.ty);
            self.comps.insert(local, Parts { ty: value.ty.clone(), atoms });
            binds.push(Bind::Many(locals.clone(), value));
            return;
        }
        // An alias of a decomposed FFA: share its components.
        if let K::Local(v) = &value.kind
            && let Some(tagged) = self.tagged.get(v).cloned()
        {
            self.tagged.insert(local, tagged);
            return;
        }
        if let K::Local(v) = &value.kind
            && let Some(cs) = self.comps.get(v)
        {
            let cs = cs.clone();
            self.comps.insert(local, cs);
            return;
        }
        binds.push(Bind::Let(local, value));
    }

    /// Rewrites a value-position operation: resolves projections of tracked FFAs to
    /// components, marshals call arguments, and boxes tracked-FFA operands that
    /// cross a uniform slot. Does not itself decide FFA-producer status.
    fn rewrite_op(&mut self, e: CExpr, binds: &mut Vec<Bind>) -> CExpr {
        let CExpr { kind, ty } = e;
        match kind {
            K::If { cond, then, els } => {
                // A-normal form also binds conditional values (including the
                // branches of &&/||). Their projections need the same component
                // rewriting as a conditional in tail position.
                let cond = Box::new(self.rewrite_atom(*cond, binds));
                let then = Box::new(self.scoped(*then, Destination::Boxed));
                let els = Box::new(self.scoped(*els, Destination::Boxed));
                CExpr::new(K::If { cond, then, els }, ty)
            }
            K::DataField { base, index, scalar, niche } => {
                if let (K::Local(v), FieldIndex::Const(0)) = (&base.kind, index)
                    && let Some(tagged) = self.tagged.get(v)
                    && let Some(payloads) = fai_core::abi::result_payloads(self.db, &tagged.ty)
                    && let Some(arm) = payloads.iter().position(|payload| *payload == ty)
                {
                    let width = tagged.widths[arm];
                    return if width == 0 {
                        tagged.components[1].clone()
                    } else {
                        CExpr::new(
                            K::MakeData {
                                tag: 0,
                                args: tagged.components[1..=usize::from(width)].to_vec(),
                                reuse: None,
                                scalars: 0,
                                niche: None,
                            },
                            ty,
                        )
                    };
                }
                if let (K::Local(v), FieldIndex::Const(i)) = (&base.kind, index)
                    && let Some(cs) = self.comps.get(v)
                {
                    return cs.atoms[i as usize].clone();
                }
                let base = Box::new(self.rewrite_atom(*base, binds));
                CExpr::new(K::DataField { base, index, scalar, niche }, ty)
            }
            K::App { func, args, reuse, alloc } => {
                let callee = self.callee_abi(&func);
                let new_args = args
                    .into_iter()
                    .enumerate()
                    .map(|(i, a)| match callee.as_ref().and_then(|abi| abi.spread_param(i)) {
                        Some(reprs) => {
                            let n = reprs.len();
                            self.spread_arg(a, n, binds)
                        }
                        None => self.rewrite_atom(a, binds),
                    })
                    .collect();
                CExpr::new(K::App { func, args: new_args, reuse, alloc }, ty)
            }
            K::MakeData { tag, args, reuse, scalars, niche } => {
                let args = args.into_iter().map(|a| self.rewrite_atom(a, binds)).collect();
                CExpr::new(K::MakeData { tag, args, reuse, scalars, niche }, ty)
            }
            K::Prim { op, args } => {
                let args = args.into_iter().map(|a| self.rewrite_atom(a, binds)).collect();
                CExpr::new(K::Prim { op, args }, ty)
            }
            K::Foreign { symbol, args, marshalled } => {
                let args = args.into_iter().map(|a| self.rewrite_atom(a, binds)).collect();
                CExpr::new(K::Foreign { symbol, args, marshalled }, ty)
            }
            K::DataTag { base, niche } => {
                if let K::Local(v) = base.kind
                    && let Some(tagged) = self.tagged.get(&v)
                {
                    return tagged.components[0].clone();
                }
                let base = Box::new(self.rewrite_atom(*base, binds));
                CExpr::new(K::DataTag { base, niche }, ty)
            }
            K::MakeClosure { func, captures, alloc } => {
                // A captured slot crosses into the environment (a uniform slot); a
                // tracked-FFA capture must be reassembled. Captures are locals, so
                // box each tracked one in place (recording the substitution).
                let captures = captures
                    .into_iter()
                    .map(|c| match self.comps.contains_key(&c) || self.tagged.contains_key(&c) {
                        true => self.materialize(c, binds),
                        false => c,
                    })
                    .collect();
                CExpr::new(K::MakeClosure { func, captures, alloc }, ty)
            }
            other => CExpr::new(other, ty),
        }
    }

    /// Rewrites an atom flowing into a boxed (uniform) position: a tracked FFA local
    /// is reassembled (cache-one); anything else is unchanged.
    fn rewrite_atom(&mut self, a: CExpr, binds: &mut Vec<Bind>) -> CExpr {
        if let K::Local(v) = &a.kind
            && (self.comps.contains_key(v) || self.tagged.contains_key(v))
        {
            let b = self.materialize(*v, binds);
            return CExpr::new(K::Local(b), a.ty);
        }
        a
    }

    /// Produces a spread argument: the N component atoms of `a` as a `Spread`.
    fn spread_arg(&mut self, a: CExpr, n: usize, binds: &mut Vec<Bind>) -> CExpr {
        let ty = a.ty.clone();
        let components = self.as_components(a, n, binds);
        CExpr::new(K::Spread { components }, ty)
    }

    /// The tail of a function: a multi-value `Spread` when the result is spread,
    /// else the operand-rewritten value.
    fn rewrite_tail(&mut self, e: CExpr, want: Destination, binds: &mut Vec<Bind>) -> CExpr {
        match want {
            Destination::Tagged(widths) => {
                let ty = e.ty.clone();
                let components = self.tagged_components(e, widths, binds);
                CExpr::new(K::Spread { components }, ty)
            }
            Destination::Aggregate(n) => {
                let ty = e.ty.clone();
                let components = self.as_components(e, n, binds);
                CExpr::new(K::Spread { components }, ty)
            }
            // A boxed (non-spread) result: an aggregate wider than the target's
            // return-register budget is returned as a cell. A decomposed FFA in
            // tail position has no register home, so reassemble it into its cell;
            // any other form (a direct construction, a boxed-returning call) lowers
            // to a boxed value through the ordinary operation rewrite.
            Destination::Boxed => {
                if let K::Local(v) = &e.kind
                    && (self.comps.contains_key(v) || self.tagged.contains_key(v))
                {
                    let b = self.materialize(*v, binds);
                    return CExpr::new(K::Local(b), e.ty);
                }
                self.rewrite_op(e, binds)
            }
        }
    }

    /// The N component atoms of an aggregate, decomposing or exploding as needed
    /// (binding into `binds`).
    fn as_components(&mut self, e: CExpr, n: usize, binds: &mut Vec<Bind>) -> Vec<CExpr> {
        // A construction: its arguments are the components.
        if let K::MakeData { args, reuse: None, .. } = &e.kind
            && (ffa_arity(&e.ty).is_some()
                || fai_core::ir::integer_state_pair(&e.ty)
                || result_aggregate_width(self.db, &e.ty).is_some())
        {
            return args.iter().cloned().map(|arg| self.rewrite_atom(arg, binds)).collect();
        }
        // A decomposed FFA local: its tracked components.
        if let K::Local(v) = &e.kind
            && let Some(cs) = self.comps.get(v)
        {
            return cs.atoms.clone();
        }
        // A saturated spread-returning call: marshal its arguments (a spread
        // argument becomes a `Spread` of components — without this its operands stay
        // raw), then bind its result components via a `LetMany`.
        if self.spread_call_arity(&e).is_some() {
            let ty = e.ty.clone();
            let call = self.rewrite_op(e, binds);
            let m = self.spread_call_arity(&call).unwrap_or(n);
            debug_assert_eq!(m, n);
            let locals: Vec<LocalId> = (0..n).map(|_| self.fresh()).collect();
            binds.push(Bind::Many(locals.clone(), call));
            return typed_components(&locals, &ty);
        }
        // A boxed FFA value (a boxed local/param/capture, a CAF, a generic call
        // result, a field of a larger cell): explode it with field loads. The base
        // keeps its **real** type (so reference counting drops it through the
        // correct, descriptor-aware path — not a fabricated tuple shape).
        let base_ty = e.ty.clone();
        let e = self.rewrite_op(e, binds);
        let base = self.bind(e, binds);
        let fields = fai_core::ir::aggregate_field_types(&base_ty)
            .filter(|fields| fields.len() == n)
            .unwrap_or_else(|| vec![float_ty(); n]);
        (0..n)
            .map(|i| {
                let c = self.fresh();
                let proj = CExpr::new(
                    K::DataField {
                        base: Box::new(CExpr::new(K::Local(base), base_ty.clone())),
                        index: FieldIndex::Const(u32::try_from(i).unwrap_or(0)),
                        scalar: fields[i] == float_ty(),
                        niche: None,
                    },
                    fields[i].clone(),
                );
                binds.push(Bind::Let(c, proj));
                CExpr::new(K::Local(c), fields[i].clone())
            })
            .collect()
    }

    /// Reassembles decomposed local `v` into a correctly tagged cell, at most
    /// once per scope, returning the boxed local.
    fn materialize(&mut self, v: LocalId, binds: &mut Vec<Bind>) -> LocalId {
        if let Some(&b) = self.boxed.get(&v) {
            return b;
        }
        if let Some(tagged) = self.tagged.get(&v).cloned() {
            let payloads =
                fai_core::abi::result_payloads(self.db, &tagged.ty).expect("Result payloads");
            let branch = |arm: usize, this: &mut Self| {
                let width = tagged.widths[arm];
                let payload = if width == 0 {
                    tagged.components[1].clone()
                } else {
                    CExpr::new(
                        K::MakeData {
                            tag: 0,
                            args: tagged.components[1..=usize::from(width)].to_vec(),
                            reuse: None,
                            scalars: 0,
                            niche: None,
                        },
                        payloads[arm].clone(),
                    )
                };
                let payload_binding = (width > 0).then(|| this.fresh());
                let argument = payload_binding.map_or_else(
                    || payload.clone(),
                    |local| CExpr::new(K::Local(local), payload.ty.clone()),
                );
                let result = CExpr::new(
                    K::MakeData {
                        tag: arm as u32,
                        args: vec![argument],
                        reuse: None,
                        scalars: 0,
                        niche: None,
                    },
                    tagged.ty.clone(),
                );
                if let Some(local) = payload_binding {
                    CExpr::new(
                        K::Let { local, value: Box::new(payload), body: Box::new(result) },
                        tagged.ty.clone(),
                    )
                } else {
                    result
                }
            };
            let test = CExpr::new(
                K::Prim {
                    op: Prim::Eq,
                    args: vec![
                        tagged.components[0].clone(),
                        CExpr::new(K::Lit(Lit::Int(0)), Ty::int()),
                    ],
                },
                Ty::Con(Con::Bool),
            );
            let test = self.bind(test, binds);
            let test = CExpr::new(K::Local(test), Ty::Con(Con::Bool));
            let then = Box::new(branch(0, self));
            let els = Box::new(branch(1, self));
            let cell = CExpr::new(K::If { cond: Box::new(test), then, els }, tagged.ty);
            let b = self.fresh();
            binds.push(Bind::Let(b, cell));
            self.boxed.insert(v, b);
            return b;
        }
        let Parts { ty, atoms } = self.comps[&v].clone();
        let scalars = fai_core::ir::scalar_field_mask(atoms.iter().map(|atom| &atom.ty));
        let cell =
            CExpr::new(K::MakeData { tag: 0, args: atoms, reuse: None, scalars, niche: None }, ty);
        let b = self.fresh();
        binds.push(Bind::Let(b, cell));
        self.boxed.insert(v, b);
        b
    }

    /// Binds `e` to a fresh local unless it is already one, returning the local.
    fn bind(&mut self, e: CExpr, binds: &mut Vec<Bind>) -> LocalId {
        if let K::Local(l) = &e.kind {
            return *l;
        }
        let l = self.fresh();
        binds.push(Bind::Let(l, e));
        l
    }

    /// The component count if `call` is a **saturated** direct call whose callee
    /// returns a spread aggregate, else `None`.
    fn spread_call_arity(&self, call: &CExpr) -> Option<usize> {
        if matches!(call.kind, K::Prim { .. }) && self.result_call_layout(call).is_some() {
            return Some(2);
        }
        if let K::App { args, .. } = &call.kind {
            let abi = self.callee_abi(&app_func(call))?;
            if args.len() == abi.params.len() {
                return abi.spread_return().map(<[_]>::len);
            }
        }
        None
    }

    /// Native entries opt in with a resource-free, tag-plus-one-payload contract.
    /// The logical type must still be the actual Prelude Result declaration.
    fn result_call_layout(&self, call: &CExpr) -> Option<[u8; 2]> {
        if let K::Prim { op, args } = &call.kind {
            let borrowed = args.first().is_some_and(|arg| op.borrows_operand(&arg.ty));
            return (args.len() == op.arity()
                && op.native_result_symbol(borrowed).is_some()
                && fai_core::abi::result_payloads(self.db, &call.ty).is_some())
            .then_some([0, 0]);
        }
        self.callee_abi(&app_func(call)).and_then(|abi| abi.tagged_result())
    }

    /// The callee ABI of a direct call to a top-level definition, else `None`.
    fn callee_abi(&self, func: &CExpr) -> Option<Arc<FnAbi>> {
        if let K::Global(def) = &func.kind { Some(abi_of(self.db, *def)) } else { None }
    }

    fn uniform(&mut self, value: CExpr, binds: &mut Vec<Bind>) -> CExpr {
        // A separate local crosses the uniform boundary without changing the
        // scalar/niche classification of the original operand.
        let value = self.rewrite_atom(value, binds);
        let local = self.fresh();
        binds.push(Bind::Let(local, value));
        CExpr::new(K::Local(local), Ty::Error)
    }

    fn tagged_components(
        &mut self,
        e: CExpr,
        widths: [u8; 2],
        binds: &mut Vec<Bind>,
    ) -> Vec<CExpr> {
        let n = result_words(widths);
        if let K::Local(local) = e.kind
            && let Some(tagged) = self.tagged.get(&local)
        {
            debug_assert_eq!(tagged.widths, widths);
            return tagged.components.clone();
        }
        if let K::MakeData { tag, ref args, reuse: None, .. } = e.kind
            && tag < 2
            && args.len() == 1
        {
            let width = widths[tag as usize];
            let payload = args[0].clone();
            let fields = if width == 0 {
                vec![payload]
            } else {
                self.as_components(payload, usize::from(width), binds)
            };
            let mut result = vec![CExpr::new(K::Lit(Lit::Int(i64::from(tag))), Ty::int())];
            result.extend(fields.into_iter().map(|field| self.uniform(field, binds)));
            result.resize_with(n, || CExpr::new(K::Lit(Lit::Unit), Ty::Error));
            return result;
        }
        if self.result_call_layout(&e) == Some(widths) && self.spread_call_arity(&e) == Some(n) {
            let locals: Vec<_> = (0..n).map(|_| self.fresh()).collect();
            let mut call = self.rewrite_op(e, binds);
            call.ty = tagged_transport(n);
            binds.push(Bind::Many(locals.clone(), call));
            return tagged_locals(&locals);
        }
        // A boxed producer keeps its normal call boundary. Acquire its payload
        // once, then read tuple slots only under the corresponding tag test.
        let ty = e.ty.clone();
        let e = self.rewrite_op(e, binds);
        let base = self.bind(e, binds);
        let base = CExpr::new(K::Local(base), ty);
        let tag = self.fresh();
        binds.push(Bind::Let(
            tag,
            CExpr::new(K::DataTag { base: Box::new(base.clone()), niche: None }, Ty::int()),
        ));
        let payload = self.fresh();
        binds.push(Bind::Let(
            payload,
            CExpr::new(
                K::DataField {
                    base: Box::new(base),
                    index: FieldIndex::Const(0),
                    scalar: false,
                    niche: None,
                },
                Ty::Error,
            ),
        ));
        let tag = CExpr::new(K::Local(tag), Ty::int());
        let payload = CExpr::new(K::Local(payload), Ty::Error);
        let mut result = vec![tag.clone()];
        for index in 0..n - 1 {
            let field = |arm: usize| {
                if widths[arm] == 0 {
                    if index == 0 {
                        payload.clone()
                    } else {
                        CExpr::new(K::Lit(Lit::Unit), Ty::Error)
                    }
                } else if index < usize::from(widths[arm]) {
                    CExpr::new(
                        K::DataField {
                            base: Box::new(payload.clone()),
                            index: FieldIndex::Const(index as u32),
                            scalar: false,
                            niche: None,
                        },
                        Ty::Error,
                    )
                } else {
                    CExpr::new(K::Lit(Lit::Unit), Ty::Error)
                }
            };
            let test = CExpr::new(
                K::Prim {
                    op: Prim::Eq,
                    args: vec![tag.clone(), CExpr::new(K::Lit(Lit::Int(0)), Ty::int())],
                },
                Ty::Con(Con::Bool),
            );
            // Ownership insertion expects conditions in A-normal form. The tag
            // is also returned, so its comparison must receive a balanced use.
            let test = self.bind(test, binds);
            let test = CExpr::new(K::Local(test), Ty::Con(Con::Bool));
            let value = CExpr::new(
                K::If { cond: Box::new(test), then: Box::new(field(0)), els: Box::new(field(1)) },
                Ty::Error,
            );
            let local = self.fresh();
            binds.push(Bind::Let(local, value));
            result.push(CExpr::new(K::Local(local), Ty::Error));
        }
        result
    }
}

fn tests_tag(body: &CExpr, local: LocalId) -> bool {
    let first = match &body.kind {
        K::Let { value, .. } => value.as_ref(),
        _ => body,
    };
    matches!(&first.kind, K::DataTag { base, niche: None }
        if matches!(base.kind, K::Local(v) if v == local))
}

// LetMany describes physical results to the local-type collectors. The callee's
// logical Result type remains in its signature and in the tracked Tagged value.
fn tagged_transport(n: usize) -> Ty {
    Ty::Tuple(std::iter::once(Ty::int()).chain(std::iter::repeat_n(Ty::Error, n - 1)).collect())
}

fn tagged_locals(locals: &[LocalId]) -> Vec<CExpr> {
    locals
        .iter()
        .enumerate()
        .map(|(index, &local)| {
            CExpr::new(K::Local(local), if index == 0 { Ty::int() } else { Ty::Error })
        })
        .collect()
}

fn app_func(call: &CExpr) -> CExpr {
    if let K::App { func, .. } = &call.kind { (**func).clone() } else { error() }
}

/// Wraps `body` in `binds` (innermost last).
fn wrap(binds: Vec<Bind>, body: CExpr) -> CExpr {
    let mut out = body;
    for b in binds.into_iter().rev() {
        let ty = out.ty.clone();
        out = match b {
            Bind::Let(local, value) => {
                CExpr::new(K::Let { local, value: Box::new(value), body: Box::new(out) }, ty)
            }
            Bind::Many(locals, value) => {
                CExpr::new(K::LetMany { locals, value: Box::new(value), body: Box::new(out) }, ty)
            }
        };
    }
    out
}

fn float_ty() -> Ty {
    Ty::Con(Con::Float)
}

fn typed_components(locals: &[LocalId], ty: &Ty) -> Vec<CExpr> {
    let types = fai_core::ir::aggregate_field_types(ty)
        .filter(|fields| fields.len() == locals.len())
        .unwrap_or_else(|| vec![float_ty(); locals.len()]);
    locals.iter().zip(types).map(|(&local, ty)| CExpr::new(K::Local(local), ty)).collect()
}

fn local_f64(l: LocalId) -> CExpr {
    CExpr::new(K::Local(l), float_ty())
}

fn error() -> CExpr {
    CExpr::new(K::Error, Ty::Error)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_selected_result_can_be_read_and_then_boxed_for_a_callback() {
        let source = r#"module M
run : Bool -> String -> (Result (String * String) String -> Int) -> Int
let run b s use =
  let x = if b then Ok (s, s) else Err s
  match x with
  | Ok (a, _) -> String.length a + use x
  | Err e -> String.length e
"#;
        crate::tests::check_program(source, "run").unwrap();
    }

    #[test]
    fn a_branch_between_borrowed_results_keeps_its_boxes() {
        let source = r#"module M
run : Bool -> Result Int String -> Result Int String -> Int
let run b x y =
  let selected = if b then x else y
  match selected with | Ok n -> n | Err _ -> 0
"#;
        let ir = crate::tests::observed_rc(source, "run");
        assert!(!ir.contains("letmany"), "{ir}");
        crate::tests::check_program(source, "run").unwrap();
    }

    #[test]
    fn a_tag_only_test_does_not_split_a_resource_owner() {
        let source = r#"module M
run : Bool -> Reader -> Bool
let run b reader =
  let selected = if b then Ok reader else Err "closed"
  match selected with | Ok _ -> true | Err _ -> false
"#;
        let ir = crate::tests::observed_rc(source, "run");
        assert!(!ir.contains("letmany"), "{ir}");
        crate::tests::check_program(source, "run").unwrap();
    }

    #[test]
    fn unpacking_an_indirect_result_balances_its_reused_tag() {
        let source = "module M\nrun : (Unit -> Result Int String) -> Result Int String\nlet run produce = produce ()\n";
        crate::tests::check_program(source, "run").unwrap();
    }

    #[test]
    fn materialized_tuple_results_keep_components_alive_for_later_uses() {
        let source = "module M\nrun : (Unit -> Result (Int * Int) String) -> (Result (Int * Int) String -> Unit) -> Result (Int * Int) String\nlet run produce consume =\n  let result = produce ()\n  let ignored = consume result\n  result\n";
        crate::tests::check_program(source, "run").unwrap();
    }
}
