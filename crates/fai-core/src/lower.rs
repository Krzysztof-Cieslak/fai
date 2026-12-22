//! Lowering the surface AST to Core IR.
//!
//! [`core`] is a per-definition salsa query: it lowers one top-level binding
//! (its parameters and body) into a [`LoweredDef`], lambda-lifting nested
//! lambdas and desugaring operators, pipes, composition, and short-circuit
//! booleans. A few constructs are not yet supported by the native backend (a
//! destructuring function parameter, and the structural/short-circuit operators
//! used as first-class values); these are reported as
//! [`crate::UNSUPPORTED_NATIVE`] and lowered to an error placeholder, so an
//! unused such definition never blocks a build (only the reachable closure is
//! lowered).

use std::sync::Arc;

use fai_db::{Db, SourceFile, emit};
use fai_diagnostics::Diagnostic;
use fai_resolve::{
    CtorRef, DefId, InterfaceRef, LocalId, Res, ResolvedBodies, interface_decls, resolve,
    type_decls,
};
use fai_span::{Span, TextRange};
use fai_syntax::Symbol;
use fai_syntax::ast::{
    BinOp, ExprId, ExprKind, FieldInit, MatchArm, MethodImpl, Module, PatId, PatKind, UnOp,
    classify_op, classify_prefix,
};
use fai_types::{
    BodyTypes, Con, RecordRow, RowEnd, RowVarId, Scheme, Ty, body_types, constructor_scheme,
    evidence_requirements,
};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::ir::{
    CExpr, ClosureAlloc, CoreFn, ExprKind as K, FieldIndex, FnId, Lit, LoweredDef, Prim,
};
use crate::{ROW_POLY_UNSUPPORTED, UNSUPPORTED_NATIVE};

/// The built-in `List` constructor tags: `[]` is `Nil`, `x :: xs` is `Cons`.
const NIL_TAG: u32 = 0;
const CONS_TAG: u32 = 1;

/// Lowers `name`'s definition in `file` to Core IR.
#[salsa::tracked]
pub fn core(db: &dyn Db, file: SourceFile, name: Symbol) -> Arc<LoweredDef> {
    let parsed = fai_syntax::parse(db, file);
    let resolved = resolve(db, file);
    let types = body_types(db, file, name);
    let types = crate::representation::body_types(db, &types);
    let def = DefId::new(file.source(db), name);

    // A `foreign` declaration has no Fai body: synthesize its entry as the
    // un-wrapped eta-expansion `fn(p0 … pn) = Foreign{symbol, [p0 … pn]}` — a
    // direct-callable entry. A saturated call to it folds to a bare `Foreign` node
    // (the foreign-wrapper inliner); a first-class reference compiles this entry.
    if let Some(native) = foreign_symbol(db, file, &parsed.module, name) {
        // A user (non-std) `foreign` uses the marshalled ABI; the built-in host
        // capabilities (declared in std) use the raw value ABI.
        let marshalled = !file.is_std(db);
        let (parameter_types, result_type) = crate::abi::foreign_signature(db, file, name);
        let mut next = first_free_local(&resolved);
        let params: Vec<LocalId> = (0..parameter_types.len())
            .map(|_| {
                let l = LocalId::from_index(next);
                next += 1;
                l
            })
            .collect();
        let args = params
            .iter()
            .zip(parameter_types)
            .map(|(&p, ty)| CExpr::new(K::Local(p), ty))
            .collect();
        let body = CExpr::new(K::Foreign { symbol: native, args, marshalled }, result_type);
        return Arc::new(LoweredDef {
            def,
            fns: vec![CoreFn { params, captures: Vec::new(), body }],
            entry_borrowed: Vec::new(),
            reuse_entry: None,
            entry_spread_params: Vec::new(),
            data_shapes: Vec::new(),
        });
    }

    let Some((params, body)) = binding_body(db, file, &parsed.module, name) else {
        return Arc::new(LoweredDef {
            def,
            fns: vec![CoreFn { params: Vec::new(), captures: Vec::new(), body: error_expr() }],
            entry_borrowed: Vec::new(),
            reuse_entry: None,
            entry_spread_params: Vec::new(),
            data_shapes: Vec::new(),
        });
    };

    let mut lowerer = Lowerer {
        db,
        file,
        module: &parsed.module,
        resolved: &resolved,
        types: &types,
        next_local: first_free_local(&resolved),
        fns: vec![placeholder_fn()],
        evidence: FxHashMap::default(),
        aliases: FxHashMap::default(),
        alternative_locals: FxHashMap::default(),
        match_tags: FxHashMap::default(),
        emit_unsupported: true,
        failed: std::cell::Cell::new(false),
    };

    let param_locals = lowerer.parameter_slots(&params);
    // Offset-evidence parameters precede the real parameters; allocate and bind
    // them before lowering the body so row-polymorphic field accesses can use
    // them, and so calls supply them in the type-derived canonical order.
    let evidence_params = lowerer.bind_evidence_params(&params, body);
    let body = lowerer.parameter_body(&params, &param_locals, body);
    let mut all_params = evidence_params;
    all_params.extend(param_locals);
    lowerer.fns[0] = CoreFn { params: all_params, captures: Vec::new(), body };
    Arc::new(LoweredDef {
        def,
        fns: lowerer.fns,
        entry_borrowed: Vec::new(),
        reuse_entry: None,
        entry_spread_params: Vec::new(),
        data_shapes: Vec::new(),
    })
}

/// The lowered pieces of a `(params, body)` form, for callers that assemble their
/// own enclosing function(s) — e.g. the contract harness synthesizer. The body's
/// nested lambdas are `lifted` (a `MakeClosure { func: FnId(i) }` in `body` refers
/// to `lifted[i - 1]`, so placing `lifted` at `fns[1..]` keeps the indices valid).
pub struct LoweredBody {
    /// The lowered body expression.
    pub body: CExpr,
    /// The body's lifted lambdas, in `FnId` order starting at 1.
    pub lifted: Vec<CoreFn>,
    /// The local slot bound by each parameter, in order.
    pub param_locals: Vec<LocalId>,
    /// The first local index free after lowering (for synthesizing more locals).
    pub next_local: usize,
    /// Whether lowering encountered an invalid or unsupported construct. An
    /// unreachable match fallthrough is not a failure, even though it traps if run.
    pub has_errors: bool,
}

/// Lowers a `(params, body)` form (parameters as monomorphic locals, no
/// offset-evidence) to its body expression plus lifted lambdas. Used to lower a
/// contract body, which the contract synthesizer wraps in a harness; `types` is
/// the contract's [`fai_types::contract_body_types`].
#[must_use]
pub fn lower_params_body(
    db: &dyn Db,
    file: SourceFile,
    params: &[PatId],
    body: ExprId,
    types: &BodyTypes,
) -> LoweredBody {
    let parsed = fai_syntax::parse(db, file);
    let resolved = resolve(db, file);
    let types = crate::representation::body_types(db, types);
    let mut lowerer = Lowerer {
        db,
        file,
        module: &parsed.module,
        resolved: &resolved,
        types: &types,
        next_local: first_free_local(&resolved),
        fns: vec![placeholder_fn()],
        evidence: FxHashMap::default(),
        aliases: FxHashMap::default(),
        alternative_locals: FxHashMap::default(),
        match_tags: FxHashMap::default(),
        // The contract synthesizer runs outside a tracked query, so it must not
        // accumulate diagnostics; the explicit failure flag lets the caller
        // reject unsupported constructs without rejecting unreachable fallthroughs.
        emit_unsupported: false,
        failed: std::cell::Cell::new(false),
    };
    let param_locals = lowerer.parameter_slots(params);
    let body = lowerer.parameter_body(params, &param_locals, body);
    let lifted = lowerer.fns.split_off(1);
    LoweredBody {
        body,
        lifted,
        param_locals,
        next_local: lowerer.next_local,
        has_errors: lowerer.failed.get(),
    }
}

/// The body item (params + body expr) of a definition with qualified `name`,
/// located by its binding item (so a nested definition is found by its
/// module-qualified name, not the local name in the AST).
fn binding_body(
    db: &dyn Db,
    file: SourceFile,
    module: &Module,
    name: Symbol,
) -> Option<(Vec<PatId>, ExprId)> {
    let binding = fai_resolve::module_defs(db, file).get(name)?.binding;
    match &module.items[binding.index()].kind {
        fai_syntax::ast::ItemKind::Binding { params, body, .. } => Some((params.clone(), *body)),
        _ => None,
    }
}

/// The decoded native symbol of a `foreign` declaration named `name`, if it is one.
fn foreign_symbol(db: &dyn Db, file: SourceFile, module: &Module, name: Symbol) -> Option<Symbol> {
    let binding = fai_resolve::module_defs(db, file).get(name)?.binding;
    let fai_syntax::ast::ItemKind::Foreign { symbol, .. } = &module.items[binding.index()].kind
    else {
        return None;
    };
    let decoded = crate::lit::decode_string(symbol.as_str());
    let native = Symbol::intern(&String::from_utf8_lossy(&decoded));
    Some(native)
}

/// The first `LocalId` index not used by resolution (so synthesized binders —
/// e.g. composition's parameter — never collide with real locals).
fn first_free_local(resolved: &ResolvedBodies) -> usize {
    resolved.pat_locals.values().map(|l| l.index() + 1).max().unwrap_or(0)
}

fn placeholder_fn() -> CoreFn {
    CoreFn { params: Vec::new(), captures: Vec::new(), body: error_expr() }
}

fn error_expr() -> CExpr {
    CExpr::new(K::Error, Ty::Error)
}

/// An immediate `Int` literal (used for statically known offset evidence).
fn int_lit(n: i64) -> CExpr {
    CExpr::new(K::Lit(Lit::Int(n)), Ty::int())
}

/// The per-definition lowering state.
struct Lowerer<'a> {
    db: &'a dyn Db,
    file: SourceFile,
    module: &'a Module,
    resolved: &'a ResolvedBodies,
    types: &'a BodyTypes,
    next_local: usize,
    fns: Vec<CoreFn>,
    /// Offset evidence for the definition's row variables: the integer local
    /// holding the count of the row's hidden fields before each lacked label.
    /// Keyed by the row variable's body-numbered id and the label.
    evidence: FxHashMap<(RowVarId, Symbol), LocalId>,
    /// Function-valued `let` aliases: a local bound directly to a top-level
    /// function value (`let g = f`, `f` a non-row-polymorphic function) maps to
    /// that function, so every use of the local is copy-propagated to `Global f`.
    /// This turns `g x` into a direct call and drops the redundant binding. Keyed by
    /// the (unique) `LocalId`, so it is scope-exact and append-only.
    aliases: FxHashMap<LocalId, DefId>,
    /// While collecting one alternative's values, keep its definitions
    /// distinct from the common locals visible in the arm body.
    alternative_locals: FxHashMap<LocalId, LocalId>,
    /// One typed tag observation per active match's root scrutinee.
    match_tags: FxHashMap<LocalId, MatchTag>,
    /// Whether to accumulate unsupported-construct diagnostics. The per-definition
    /// `core` query does (it runs inside salsa); a caller outside a tracked query
    /// (the contract synthesizer) uses the explicit failure flag instead, so it
    /// never accumulates outside an active query.
    emit_unsupported: bool,
    failed: std::cell::Cell<bool>,
}

struct MatchTag {
    local: LocalId,
    niche: Option<crate::niche::NicheKind>,
    used: bool,
}

/// A refutable arm may have several ways to reject the input. In a tree IR
/// each copy of a nontrivial fallback would include all the following arms.
/// Test such a pattern with Boolean leaves, then project its bindings only
/// on the successful edge. Simple patterns retain their single decision.
#[derive(Clone)]
enum OnMiss {
    Continue(CExpr),
    Test,
    Bind,
}

impl OnMiss {
    fn branch(self, cond: CExpr, success: CExpr) -> CExpr {
        let fail = match self {
            Self::Bind => return success,
            Self::Test => boolean(false),
            Self::Continue(fail) => fail,
        };
        let ty = success.ty.clone();
        CExpr::new(K::If { cond: Box::new(cond), then: Box::new(success), els: Box::new(fail) }, ty)
    }

    fn needs_field(&self, module: &Module, pat: PatId) -> bool {
        match self {
            Self::Continue(_) => !matches!(module.pat(pat).kind, PatKind::Wildcard),
            Self::Test => pattern_shape(module, pat).tests != 0,
            Self::Bind => pattern_shape(module, pat).binds,
        }
    }
}

fn boolean(value: bool) -> CExpr {
    CExpr::new(K::Lit(Lit::Bool(value)), Ty::bool())
}

#[derive(Clone, Copy, Default)]
struct PatternShape {
    tests: usize,
    binds: bool,
}

fn pattern_shape(module: &Module, pat: PatId) -> PatternShape {
    let mut shape = PatternShape::default();
    let mut include = |child| {
        let nested = pattern_shape(module, child);
        shape.tests += nested.tests;
        shape.binds |= nested.binds;
    };
    match &module.pat(pat).kind {
        PatKind::Wildcard | PatKind::Unit => {}
        PatKind::Var(_) => shape.binds = true,
        PatKind::Paren(inner) => include(*inner),
        PatKind::As { pat, .. } => {
            include(*pat);
            shape.binds = true;
        }
        PatKind::Tuple(fields) | PatKind::Or(fields) => fields.iter().copied().for_each(include),
        PatKind::Record { fields, .. } => fields.iter().map(|f| f.pat).for_each(include),
        PatKind::List(fields) => {
            fields.iter().copied().for_each(include);
            shape.tests += fields.len() + 1; // One cons per element, then nil.
        }
        PatKind::Cons { head, tail } => {
            include(*head);
            include(*tail);
            shape.tests += 1;
        }
        PatKind::Constructor { args, .. } => {
            args.iter().copied().for_each(include);
            shape.tests += 1;
        }
        PatKind::Error
        | PatKind::Int(_)
        | PatKind::Float(_)
        | PatKind::Char(_)
        | PatKind::Bool(_)
        | PatKind::String(_) => {
            shape.tests = 1;
        }
    }
    shape
}

impl Lowerer<'_> {
    fn span(&self, range: TextRange) -> Span {
        Span::new(self.file.source(self.db), range)
    }

    fn ty_of(&self, expr: ExprId) -> Ty {
        self.types.get(expr).cloned().unwrap_or(Ty::Error)
    }

    fn failure(&self) -> CExpr {
        self.failed.set(true);
        error_expr()
    }

    /// Reports an unsupported construct and yields an error placeholder.
    fn unsupported(&self, range: TextRange, feature: &str) -> CExpr {
        if self.emit_unsupported {
            emit(
                self.db,
                Diagnostic::error(
                    UNSUPPORTED_NATIVE,
                    format!("{feature} is not supported by the native backend yet"),
                    self.span(range),
                )
                .with_help(
                    "the M3 native subset is Int, Bool, String, functions, let, if, and arithmetic",
                ),
            );
        }
        self.failure()
    }

    fn fresh_local(&mut self) -> LocalId {
        let id = LocalId::from_index(self.next_local);
        self.next_local += 1;
        id
    }

    /// Appends a lifted function, returning its id.
    fn push_fn(&mut self, f: CoreFn) -> FnId {
        let id = FnId(u32::try_from(self.fns.len()).expect("function-id overflow"));
        self.fns.push(f);
        id
    }

    /// The local bound by a parameter/let pattern (var or wildcard only).
    fn param_local(&mut self, pat: PatId) -> LocalId {
        match self.module.pat(pat).kind {
            PatKind::Var(_) | PatKind::Wildcard => {
                self.resolved.local_of(pat).unwrap_or_else(|| self.fresh_local())
            }
            PatKind::Paren(inner) => self.param_local(inner),
            _ => {
                self.unsupported(self.module.pat(pat).span, "this pattern");
                self.fresh_local()
            }
        }
    }

    /// A destructuring parameter has a single incoming slot. Its binders
    /// become projections in the callee before closure capture analysis.
    fn parameter_slots(&mut self, params: &[PatId]) -> Vec<LocalId> {
        params
            .iter()
            .map(|&pattern| {
                if is_simple_binder(self.module, pattern) {
                    self.param_local(pattern)
                } else {
                    self.fresh_local()
                }
            })
            .collect()
    }

    fn parameter_body(&mut self, params: &[PatId], slots: &[LocalId], body: ExprId) -> CExpr {
        let mut inner = self.lower_expr(body);
        for (&pat, &slot) in params.iter().zip(slots).rev() {
            if !is_simple_binder(self.module, pat) {
                let ty = self.types.pat_type(pat).cloned().unwrap_or(Ty::Error);
                inner = self.compile_arm(slot, &ty, pat, inner, error_expr());
            }
        }
        inner
    }

    fn lower_expr(&mut self, expr: ExprId) -> CExpr {
        let ty = self.ty_of(expr);
        let node = self.module.expr(expr);
        let kind = match &node.kind {
            ExprKind::Int(raw) => {
                let Some(value) = crate::lit::decode_int(raw.as_str()) else {
                    return self.failure();
                };
                // A numeric literal defaults to Int, but a Float context
                // selects a binary64 constant directly during inference.
                if matches!(ty, Ty::Con(Con::Float)) {
                    K::Lit(Lit::Float((value as f64).to_bits()))
                } else {
                    K::Lit(Lit::Int(value))
                }
            }
            ExprKind::String(raw) => K::Lit(Lit::Str(crate::lit::decode_string(raw.as_str()))),
            ExprKind::Unit => K::Lit(Lit::Unit),
            ExprKind::Float(raw) => K::Lit(Lit::Float(crate::lit::decode_float(raw.as_str()))),
            ExprKind::Char(raw) => {
                K::Lit(Lit::Char(crate::lit::decode_char(raw.as_str()).unwrap_or('\0')))
            }
            ExprKind::Var(_) => return self.lower_ref(expr),
            ExprKind::Field { base, field } => {
                // A qualified `Module.x` is recorded in resolution; otherwise it
                // is ordinary record field access.
                if self.resolved.get(expr).is_some() {
                    return self.lower_ref(expr);
                }
                return self.lower_field_access(*base, *field, node.span, ty);
            }
            ExprKind::Record(fields) => return self.lower_record(fields, &ty, node.span),
            ExprKind::RecordUpdate { base, fields } => {
                return self.lower_record_update(*base, fields, &ty, node.span);
            }
            ExprKind::Instance { methods, .. } => return self.lower_instance(methods, ty),
            ExprKind::App { .. } => {
                let (head, args) = self.app_spine(expr);
                return self.lower_application(head, &args, ty);
            }
            ExprKind::Infix { op, lhs, rhs } => return self.lower_infix(*op, *lhs, *rhs, ty),
            ExprKind::Prefix { op, operand } => return self.lower_prefix(*op, *operand, ty),
            ExprKind::If { cond, then_branch, else_branch } => {
                let cond = Box::new(self.lower_expr(*cond));
                let then = Box::new(self.lower_expr(*then_branch));
                let els = Box::new(self.lower_expr(*else_branch));
                K::If { cond, then, els }
            }
            ExprKind::Lambda { params, body } => {
                return self.lower_lambda(params, *body, ty);
            }
            ExprKind::Match { scrutinee, arms } => return self.lower_match(*scrutinee, arms, ty),
            ExprKind::Block { stmts, tail } => return self.lower_block(stmts, *tail),
            ExprKind::Paren(inner) => return self.lower_expr(*inner),
            ExprKind::Tuple(elems) => {
                let args = elems.iter().map(|&e| self.lower_expr(e)).collect();
                K::MakeData {
                    tag: 0,
                    args,
                    reuse: None,
                    scalars: record_tuple_scalars(&ty),
                    niche: None,
                }
            }
            ExprKind::List(elems) => return self.lower_list(elems, ty),
            ExprKind::Array(elems) => return self.lower_array(elems, ty),
            ExprKind::Error => return self.failure(),
        };
        CExpr::new(kind, ty)
    }

    /// Lowers a name/field reference (in value position).
    fn lower_ref(&mut self, expr: ExprId) -> CExpr {
        let ty = self.ty_of(expr);
        let span = self.module.expr(expr).span;
        match self.resolved.get(expr) {
            // A local aliasing a top-level function (`let g = f`) is copy-propagated
            // to `Global f`, so a saturated use becomes a direct call and a value use
            // is `f`'s closure — exactly as if `f` had been named directly.
            Some(Res::Local(id)) => match self.aliases.get(&id) {
                Some(&def) => CExpr::new(K::Global(def), ty),
                None => CExpr::new(K::Local(id), ty),
            },
            Some(Res::Def(def)) => {
                if let Some(target) =
                    crate::test_support::test_location_target(self.db, self.file, def)
                {
                    let key = crate::test_support::test_location_key(self.db, self.file, expr);
                    let value = CExpr::new(
                        K::Lit(Lit::Str(key.into_bytes())),
                        Ty::Con(fai_types::Con::String),
                    );
                    let target_ty = Ty::arrow(Ty::Con(fai_types::Con::String), ty.clone());
                    return CExpr::new(
                        K::App {
                            func: Box::new(CExpr::new(K::Global(target), target_ty)),
                            args: vec![value],
                            reuse: Vec::new(),
                            alloc: ClosureAlloc::Heap,
                        },
                        ty,
                    );
                }
                self.def_value(def, ty)
            }
            Some(Res::Ctor(ctor)) => self.lower_ctor_value(ctor, ty),
            Some(Res::Builtin(name)) => self.lower_builtin_ref(name, ty, span),
            Some(Res::Error) | None => self.failure(),
        }
    }

    /// A reference to a top-level definition as a value. A row-polymorphic
    /// definition takes leading offset evidence; partially apply it here so the
    /// resulting value — used first-class or applied to the real arguments —
    /// already carries it. (A saturated call thus completes the partial
    /// application; `apply_n` handles both uniformly.)
    fn def_value(&mut self, def: DefId, ty: Ty) -> CExpr {
        let args = self.evidence_args(def, &ty);
        let global = CExpr::new(K::Global(def), ty.clone());
        if args.is_empty() {
            global
        } else {
            CExpr::new(
                K::App {
                    func: Box::new(global),
                    args,
                    reuse: Vec::new(),
                    alloc: ClosureAlloc::Heap,
                },
                ty,
            )
        }
    }

    /// The niche scheme of `ty` if it is a niche-eligible monomorphic `Option`,
    /// else `None` (a standard boxed value). See [`crate::niche`].
    fn niche_scheme(&self, ty: &Ty) -> Option<crate::niche::NicheKind> {
        crate::niche::niche_scheme(self.db, ty)
    }

    /// The tag and arity of a data constructor, from its declaring file.
    fn ctor_tag_arity(&self, ctor: CtorRef) -> Option<(u32, usize)> {
        let file = self.db.source_file(ctor.file)?;
        let decls = type_decls(self.db, file);
        let info = decls.ctor(ctor.name)?;
        Some((info.tag, info.arity))
    }

    /// The scalar bitmap of a constructor: bit `i` set when its `i`-th field is
    /// **declared** `Float` (a monomorphic field, not a type variable), in
    /// declaration order (the slot order). A polymorphic field (`Some : 'a -> …`,
    /// `Cons : 'a -> …`) is never scalar, so its slot stays a uniform word — the
    /// representation generic code over that constructor reads. Read from the
    /// constructor's declared scheme (`field0 -> … -> Result`).
    fn ctor_scalars(&self, ctor: CtorRef) -> u64 {
        let Some(file) = self.db.source_file(ctor.file) else { return 0 };
        let Some(scheme) = constructor_scheme(self.db, file, ctor.name) else { return 0 };
        let repr = crate::representation::runtime_type(self.db, &scheme.ty);
        let mut mask = 0u64;
        let mut ty = &repr;
        let mut i = 0usize;
        while let Ty::Arrow(from, to, _) = ty {
            if i < 64 && field_is_scalar(from) {
                mask |= 1u64 << i;
            }
            ty = to;
            i += 1;
        }
        mask
    }

    /// Lowers a constructor used as a *value*: a nullary constructor is its data
    /// immediately; an n-ary one becomes a closure `fun a0 … -> MakeData …`.
    fn lower_ctor_value(&mut self, ctor: CtorRef, ty: Ty) -> CExpr {
        let (tag, arity) = self.ctor_tag_arity(ctor).unwrap_or((0, 0));
        if arity == 0 {
            // A nullary constructor used as a value: a niche `None` (when its type
            // is a niche `Option`) carries its scheme so codegen emits the sentinel.
            let niche = self.niche_scheme(&ty);
            return CExpr::new(
                K::MakeData { tag, args: Vec::new(), reuse: None, scalars: 0, niche },
                ty,
            );
        }
        // The first-class (curried) form is reached through `apply_n`, the uniform
        // ABI, so it always builds a standard cell (niche is a monomorphic-only,
        // register-ABI optimization): keep `niche` `None` here.
        let scalars = self.ctor_scalars(ctor);
        let params: Vec<LocalId> = (0..arity).map(|_| self.fresh_local()).collect();
        let args = params.iter().map(|&p| CExpr::new(K::Local(p), Ty::Error)).collect();
        let body =
            CExpr::new(K::MakeData { tag, args, reuse: None, scalars, niche: None }, Ty::Error);
        let fn_id = self.push_fn(CoreFn { params, captures: Vec::new(), body });
        CExpr::new(
            K::MakeClosure { func: fn_id, captures: Vec::new(), alloc: ClosureAlloc::Static },
            ty,
        )
    }

    /// Reports a record operation whose required layout evidence is unavailable.
    fn unsupported_row_poly(&self, range: TextRange, feature: &str) -> CExpr {
        if self.emit_unsupported {
            emit(
                self.db,
                Diagnostic::error(
                    ROW_POLY_UNSUPPORTED,
                    format!("{feature} is not supported by the native backend yet"),
                    self.span(range),
                )
                .with_help("give the value a closed record type so the field offsets are known"),
            );
        }
        self.failure()
    }

    /// Lowers `r.x`: a constant-offset projection for a monomorphic record, or a
    /// method projection (also a constant offset) for a nominal interface.
    fn lower_field_access(
        &mut self,
        base: ExprId,
        field: Symbol,
        span: TextRange,
        ty: Ty,
    ) -> CExpr {
        let base_ty = self.ty_of(base);
        // Interface method access: the dictionary stores method closures sorted
        // by name, so the method's index is a constant offset.
        if let Some(iref) = interface_head(&base_ty) {
            return match self.interface_method_index(iref, field) {
                Some(index) => {
                    let b = self.lower_expr(base);
                    CExpr::new(
                        K::DataField {
                            base: Box::new(b),
                            index: FieldIndex::Const(index),
                            scalar: false,
                            niche: None,
                        },
                        ty,
                    )
                }
                None => self.failure(),
            };
        }
        match record_field_index(&base_ty, field) {
            Some(index) => {
                // A record's field type travels in the result type, so a `Float`
                // field is a scalar slot read raw.
                let scalar = field_is_scalar(&ty);
                let b = self.lower_expr(base);
                CExpr::new(
                    K::DataField {
                        base: Box::new(b),
                        index: FieldIndex::Const(index),
                        scalar,
                        niche: None,
                    },
                    ty,
                )
            }
            None => self.row_poly_field(base, &base_ty, field, span, ty),
        }
    }

    /// Lowers a field access on a *row-polymorphic* record: the slot is the count
    /// of the record's statically known fields that precede `field` plus the
    /// row's offset evidence (a leading parameter).
    fn row_poly_field(
        &mut self,
        base: ExprId,
        base_ty: &Ty,
        field: Symbol,
        span: TextRange,
        ty: Ty,
    ) -> CExpr {
        if let Ty::Record(row) = base_ty
            && let RowEnd::Open(r) = row.tail
            && let Some(&evidence) = self.evidence.get(&(r, field))
        {
            let preceding = row.fields.iter().filter(|(l, _)| l.as_str() < field.as_str()).count();
            let index = FieldIndex::Dyn { base: u32::try_from(preceding).unwrap_or(0), evidence };
            // The accessed field's type is known in the row (concrete `Float` ⇒ a
            // scalar slot; a type variable ⇒ uniform), independent of the hidden
            // fields the evidence offsets past.
            let scalar = field_is_scalar(&ty);
            let b = self.lower_expr(base);
            return CExpr::new(K::DataField { base: Box::new(b), index, scalar, niche: None }, ty);
        }
        self.unsupported_row_poly(span, "row-polymorphic record field access")
    }

    /// Allocates a leading offset-evidence parameter for each row lacks-constraint
    /// in the definition's (body-reconstructed) type, recording the local for
    /// every `(row variable, label)` so field accesses can find it. Returns the
    /// evidence parameters in canonical order (matching what callers supply).
    fn bind_evidence_params(&mut self, params: &[PatId], body: ExprId) -> Vec<LocalId> {
        let mut fn_ty = self.ty_of(body);
        for &p in params.iter().rev() {
            let pt = self.types.pat_type(p).cloned().unwrap_or(Ty::Error);
            fn_ty = Ty::arrow(pt, fn_ty);
        }
        let mut locals = Vec::new();
        for req in evidence_requirements(&Scheme::mono(fn_ty)) {
            let local = self.fresh_local();
            self.evidence.insert((req.row_var, req.label), local);
            locals.push(local);
        }
        locals
    }

    /// The offset-evidence arguments to supply when referencing `def` (whose
    /// reference has instantiated type `ref_ty`): one integer per the callee's row
    /// lacks-constraints, in the same canonical order the callee binds them.
    fn evidence_args(&self, def: DefId, ref_ty: &Ty) -> Vec<CExpr> {
        let Some(scheme) = crate::representation::definition_scheme(self.db, def) else {
            return Vec::new();
        };
        let reqs = evidence_requirements(&scheme);
        if reqs.is_empty() {
            return Vec::new();
        }
        let inst = fai_types::evidence::row_instantiations(&scheme.ty, ref_ty);
        reqs.iter().map(|req| self.evidence_value(req.row_var, req.label, &inst)).collect()
    }

    /// The evidence value for `(row_var, label)` under a call's row instantiation:
    /// the statically known count of preceding fields plus, when the row resolves
    /// to an extension of one of *this* function's row variables, that variable's
    /// own evidence (threaded through).
    fn evidence_value(
        &self,
        row_var: RowVarId,
        label: Symbol,
        inst: &FxHashMap<RowVarId, RecordRow>,
    ) -> CExpr {
        let Some(row) = inst.get(&row_var) else {
            return int_lit(0);
        };
        let preceding = row.fields.iter().filter(|(l, _)| l.as_str() < label.as_str()).count();
        let preceding = i64::try_from(preceding).unwrap_or(0);
        match row.tail {
            RowEnd::Closed => int_lit(preceding),
            RowEnd::Open(s) => match self.evidence.get(&(s, label)).copied() {
                Some(local) => {
                    let caller = CExpr::new(K::Local(local), Ty::int());
                    if preceding == 0 {
                        caller
                    } else {
                        CExpr::new(
                            K::Prim { op: Prim::IntAdd, args: vec![int_lit(preceding), caller] },
                            Ty::int(),
                        )
                    }
                }
                None => int_lit(preceding),
            },
        }
    }

    /// The index of `method` in interface `iref`'s dictionary (its methods sorted
    /// by name), or `None` if the method is unknown.
    fn interface_method_index(&self, iref: InterfaceRef, method: Symbol) -> Option<u32> {
        let file = self.db.source_file(iref.file)?;
        let decls = interface_decls(self.db, file);
        let info = decls.interface_named(iref.name)?;
        let mut names: Vec<Symbol> = info.methods.clone();
        names.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        names.iter().position(|&n| n == method).map(|i| u32::try_from(i).unwrap_or(0))
    }

    /// Lowers an interface instance to a dictionary `MakeData{tag:0, …}` whose
    /// method closures are stored sorted by name (matching method access).
    fn lower_instance(&mut self, methods: &[MethodImpl], ty: Ty) -> CExpr {
        let mut sorted: Vec<&MethodImpl> = methods.iter().collect();
        sorted.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
        let args: Vec<CExpr> = sorted
            .iter()
            .map(|m| {
                if m.params.is_empty() {
                    // A value-shaped method stores its value directly.
                    self.lower_expr(m.body)
                } else {
                    self.lower_lambda(&m.params, m.body, Ty::Error)
                }
            })
            .collect();
        // A dictionary's slots are method closures/values, never scalar floats.
        CExpr::new(K::MakeData { tag: 0, args, reuse: None, scalars: 0, niche: None }, ty)
    }

    /// Lowers a record literal to a tagless composite, fields in canonical
    /// (sorted-label) order so projections line up.
    fn lower_record(&mut self, fields: &[FieldInit], ty: &Ty, _span: TextRange) -> CExpr {
        let mut sorted: Vec<&FieldInit> = fields.iter().collect();
        sorted.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
        let args = sorted.iter().map(|f| self.lower_expr(f.value)).collect();
        CExpr::new(
            K::MakeData {
                tag: 0,
                args,
                reuse: None,
                scalars: record_tuple_scalars(ty),
                niche: None,
            },
            ty.clone(),
        )
    }

    /// Lowers `{ base with x = v, … }` to a fresh record copying the unchanged
    /// fields (monomorphic only; a row-polymorphic update is deferred).
    fn lower_record_update(
        &mut self,
        base: ExprId,
        fields: &[FieldInit],
        ty: &Ty,
        span: TextRange,
    ) -> CExpr {
        let Ty::Record(row) = ty else {
            return self.unsupported_row_poly(span, "record update");
        };
        if row.tail != RowEnd::Closed {
            return self.lower_row_poly_update(base, fields, ty, span);
        }
        let base_c = self.lower_expr(base);
        // Project the unchanged fields from a single base local. When the base is
        // already a local, use it directly rather than binding an alias: an alias
        // would split the base's reference count (the new-value expressions read
        // the original), preventing the record from being recognized as unique and
        // reused in place. A compound base is bound once to avoid re-evaluating it.
        let (base_local, wrap) = match base_c.kind {
            K::Local(l) => (l, None),
            _ => (self.fresh_local(), Some(base_c)),
        };
        let row_fields = row.fields.clone();
        let mut args = Vec::with_capacity(row_fields.len());
        for (index, (label, field_ty)) in row_fields.iter().enumerate() {
            if let Some(f) = fields.iter().find(|f| f.name == *label) {
                args.push(self.lower_expr(f.value));
            } else {
                // Copy an unchanged field, reading a `Float` slot raw so it flows
                // straight back into the rebuilt cell's scalar slot.
                let i = u32::try_from(index).unwrap_or(0);
                let scalar = field_is_scalar(field_ty);
                let base = Box::new(CExpr::new(K::Local(base_local), Ty::Error));
                args.push(CExpr::new(
                    K::DataField { base, index: FieldIndex::Const(i), scalar, niche: None },
                    field_ty.clone(),
                ));
            }
        }
        let make = CExpr::new(
            K::MakeData {
                tag: 0,
                args,
                reuse: None,
                scalars: record_tuple_scalars(ty),
                niche: None,
            },
            ty.clone(),
        );
        match wrap {
            Some(base_c) => CExpr::new(
                K::Let { local: base_local, value: Box::new(base_c), body: Box::new(make) },
                ty.clone(),
            ),
            None => make,
        }
    }

    /// Lowers `{ base with l = v, … }` on a *row-polymorphic* record: the field
    /// count is unknown, so clone the record at runtime (by its object size) once
    /// per updated field, replacing the field at its offset-evidence slot.
    fn lower_row_poly_update(
        &mut self,
        base: ExprId,
        fields: &[FieldInit],
        ty: &Ty,
        span: TextRange,
    ) -> CExpr {
        let base_ty = self.ty_of(base);
        let Ty::Record(brow) = &base_ty else {
            return self.unsupported_row_poly(span, "record update");
        };
        let RowEnd::Open(r) = brow.tail else {
            return self.unsupported_row_poly(span, "record update");
        };
        let mut cur = self.lower_expr(base);
        for f in fields {
            let Some(&evidence) = self.evidence.get(&(r, f.name)) else {
                return self.unsupported_row_poly(span, "row-polymorphic record update");
            };
            let preceding =
                brow.fields.iter().filter(|(l, _)| l.as_str() < f.name.as_str()).count();
            let offset = self.offset_expr(i64::try_from(preceding).unwrap_or(0), evidence);
            let value = self.lower_expr(f.value);
            cur = CExpr::new(
                K::Prim { op: Prim::RecordUpdate, args: vec![cur, offset, value] },
                ty.clone(),
            );
        }
        cur
    }

    /// An `Int`-valued slot expression `preceding + evidence` for a
    /// row-polymorphic field (just the evidence when no fields precede it).
    fn offset_expr(&self, preceding: i64, evidence: LocalId) -> CExpr {
        let ev = CExpr::new(K::Local(evidence), Ty::int());
        if preceding == 0 {
            ev
        } else {
            CExpr::new(K::Prim { op: Prim::IntAdd, args: vec![int_lit(preceding), ev] }, Ty::int())
        }
    }

    /// Lowers a list literal `[a, b, …]` to nested `Cons`/`Nil` data.
    fn lower_list(&mut self, elems: &[ExprId], ty: Ty) -> CExpr {
        // A `Cons` cell's fields are the element (declared `'a`) and the tail
        // (`List 'a`), neither scalar — `List Float` keeps its elements boxed.
        let mut list = CExpr::new(
            K::MakeData { tag: NIL_TAG, args: Vec::new(), reuse: None, scalars: 0, niche: None },
            ty.clone(),
        );
        for &e in elems.iter().rev() {
            let head = self.lower_expr(e);
            list = CExpr::new(
                K::MakeData {
                    tag: CONS_TAG,
                    args: vec![head, list],
                    reuse: None,
                    scalars: 0,
                    niche: None,
                },
                ty.clone(),
            );
        }
        list
    }

    /// Lowers an array literal `[| a, b, … |]` to a pre-sized builder: one
    /// `withCapacity n` followed by an in-place `push` per element (no
    /// intermediate `List`). The capacity matches the length, so the pushes never
    /// reallocate; building a fresh array, they are all in place.
    fn lower_array(&mut self, elems: &[ExprId], ty: Ty) -> CExpr {
        let n = i64::try_from(elems.len()).unwrap_or(0);
        let mut arr =
            CExpr::new(K::Prim { op: Prim::ArrayWithCapacity, args: vec![int_lit(n)] }, ty.clone());
        for &e in elems {
            let value = self.lower_expr(e);
            arr = CExpr::new(K::Prim { op: Prim::ArrayPush, args: vec![arr, value] }, ty.clone());
        }
        arr
    }

    /// Lowers a builtin reference used as a value: booleans become literals and
    /// intrinsics (`Prim.*`, the boolean ops, `Console.writeLine`) are
    /// eta-expanded into a closure. Auto-imported core functions are ordinary
    /// `Res::Def` globals, so they never reach here.
    fn lower_builtin_ref(&mut self, name: Symbol, ty: Ty, span: TextRange) -> CExpr {
        match name.as_str() {
            "true" => return CExpr::new(K::Lit(Lit::Bool(true)), ty),
            "false" => return CExpr::new(K::Lit(Lit::Bool(false)), ty),
            _ => {}
        }
        if let Some(prim) = Prim::from_builtin(name.as_str()) {
            return self.eta_expand_prim(prim, ty);
        }
        // A built-in operator used as a value (`(+)`, `(=)`, …): eta-expand it to
        // its primitive at the use-site type.
        if classify_op(name).is_some() || classify_prefix(name).is_some() {
            return self.eta_expand_operator(name, ty, span);
        }
        self.unsupported(span, "this intrinsic")
    }

    /// Eta-expands a built-in operator used in value position to a closure over
    /// its primitive. The operand type selects the Int vs Float primitive. The
    /// structural/short-circuit operators are not yet available as values.
    fn eta_expand_operator(&mut self, name: Symbol, ty: Ty, span: TextRange) -> CExpr {
        let float = matches!(first_arg_ty(&ty), Some(Ty::Con(Con::Float)));
        let prim = match name.as_str() {
            "+" if float => Prim::FloatAdd,
            "+" => Prim::IntAdd,
            "-" if float => Prim::FloatSub,
            "-" => Prim::IntSub,
            "*" if float => Prim::FloatMul,
            "*" => Prim::IntMul,
            "/" if float => Prim::FloatDiv,
            "/" => Prim::IntDiv,
            "%" => Prim::IntRem,
            "=" => Prim::Eq,
            "++" => Prim::StrConcat,
            _ => return self.unsupported(span, "this operator as a value"),
        };
        self.eta_expand_prim(prim, ty)
    }

    /// Builds a closure `fun a0 … -> prim a0 …` for a primitive used as a value.
    fn eta_expand_prim(&mut self, prim: Prim, ty: Ty) -> CExpr {
        let params: Vec<LocalId> = (0..prim.arity()).map(|_| self.fresh_local()).collect();
        let args = params.iter().map(|&p| CExpr::new(K::Local(p), Ty::Error)).collect();
        let body = CExpr::new(K::Prim { op: prim, args }, Ty::Error);
        let fn_id = self.push_fn(CoreFn { params, captures: Vec::new(), body });
        CExpr::new(
            K::MakeClosure { func: fn_id, captures: Vec::new(), alloc: ClosureAlloc::Static },
            ty,
        )
    }

    /// Collects an application spine `f a b c` into its head and arguments.
    fn app_spine(&self, expr: ExprId) -> (ExprId, Vec<ExprId>) {
        let mut args = Vec::new();
        let mut cur = expr;
        while let ExprKind::App { func, arg } = &self.module.expr(cur).kind {
            args.push(*arg);
            cur = *func;
        }
        args.reverse();
        (cur, args)
    }

    /// Lowers an application of `head` to `args`. A saturated primitive head
    /// becomes a `Prim`; everything else routes through `apply_n`.
    fn lower_application(&mut self, head: ExprId, args: &[ExprId], ty: Ty) -> CExpr {
        if let Some(Res::Builtin(name)) = self.resolved.get(head)
            && let Some(prim) = Prim::from_builtin(name.as_str())
            && prim.arity() == args.len()
        {
            let args = args.iter().map(|&a| self.lower_expr(a)).collect();
            return CExpr::new(K::Prim { op: prim, args }, ty);
        }
        // A saturated constructor application builds its data directly.
        if let Some(Res::Ctor(ctor)) = self.resolved.get(head)
            && let Some((tag, arity)) = self.ctor_tag_arity(ctor)
            && arity == args.len()
        {
            let scalars = self.ctor_scalars(ctor);
            let niche = self.niche_scheme(&ty);
            let args = args.iter().map(|&a| self.lower_expr(a)).collect();
            return CExpr::new(K::MakeData { tag, args, reuse: None, scalars, niche }, ty);
        }
        let func = Box::new(self.lower_expr(head));
        let args = args.iter().map(|&a| self.lower_expr(a)).collect();
        CExpr::new(K::App { func, args, reuse: Vec::new(), alloc: ClosureAlloc::Heap }, ty)
    }

    /// The operator symbol held in an operator `Var` node.
    fn op_symbol(&self, op: ExprId) -> Symbol {
        match &self.module.expr(op).kind {
            ExprKind::Var(s) => *s,
            _ => Symbol::intern(""),
        }
    }

    /// Whether the operator node resolved to the built-in operator (not shadowed).
    fn is_builtin_op(&self, op: ExprId) -> bool {
        matches!(self.resolved.get(op), Some(Res::Builtin(_)))
    }

    /// Lowers an infix application. A non-shadowed built-in operator lowers to its
    /// dedicated form; otherwise it is an ordinary curried application of the
    /// resolved operator function.
    fn lower_infix(&mut self, op: ExprId, lhs: ExprId, rhs: ExprId, ty: Ty) -> CExpr {
        let sym = self.op_symbol(op);
        if self.is_builtin_op(op)
            && let Some(binop) = classify_op(sym)
        {
            return self.lower_builtin_binary(binop, lhs, rhs, ty);
        }
        self.lower_application(op, &[lhs, rhs], ty)
    }

    /// Lowers a prefix application: built-in negation, or an ordinary one-argument
    /// application of the resolved operator function.
    fn lower_prefix(&mut self, op: ExprId, operand: ExprId, ty: Ty) -> CExpr {
        let sym = self.op_symbol(op);
        if self.is_builtin_op(op) && matches!(classify_prefix(sym), Some(UnOp::Neg)) {
            let is_float = matches!(self.ty_of(operand), Ty::Con(Con::Float));
            let operand = self.lower_expr(operand);
            let kind = if is_float {
                K::Prim { op: Prim::FloatNeg, args: vec![operand] }
            } else {
                let zero = CExpr::new(K::Lit(Lit::Int(0)), Ty::int());
                K::Prim { op: Prim::IntSub, args: vec![zero, operand] }
            };
            return CExpr::new(kind, ty);
        }
        self.lower_application(op, &[operand], ty)
    }

    fn lower_builtin_binary(&mut self, op: BinOp, lhs: ExprId, rhs: ExprId, ty: Ty) -> CExpr {
        let float = matches!(self.ty_of(lhs), Ty::Con(Con::Float));
        // Arithmetic: pick the Int or Float primitive from the operand type.
        let arith = match (op, float) {
            (BinOp::Add, false) => Some(Prim::IntAdd),
            (BinOp::Sub, false) => Some(Prim::IntSub),
            (BinOp::Mul, false) => Some(Prim::IntMul),
            (BinOp::Div, false) => Some(Prim::IntDiv),
            (BinOp::Rem, false) => Some(Prim::IntRem),
            (BinOp::Add, true) => Some(Prim::FloatAdd),
            (BinOp::Sub, true) => Some(Prim::FloatSub),
            (BinOp::Mul, true) => Some(Prim::FloatMul),
            (BinOp::Div, true) => Some(Prim::FloatDiv),
            _ => None,
        };
        if let Some(op) = arith {
            let args = vec![self.lower_expr(lhs), self.lower_expr(rhs)];
            return CExpr::new(K::Prim { op, args }, ty);
        }
        // Comparison: Int/Float primitives, else structural `Compare` against 0.
        if matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) {
            return self.lower_comparison(op, lhs, rhs, float, ty);
        }
        if matches!(op, BinOp::Eq) {
            let args = vec![self.lower_expr(lhs), self.lower_expr(rhs)];
            return CExpr::new(K::Prim { op: Prim::Eq, args }, ty);
        }
        match op {
            BinOp::Ne => {
                let eq = CExpr::new(
                    K::Prim {
                        op: Prim::Eq,
                        args: vec![self.lower_expr(lhs), self.lower_expr(rhs)],
                    },
                    Ty::bool(),
                );
                CExpr::new(K::Prim { op: Prim::Not, args: vec![eq] }, ty)
            }
            // `a && b` ≡ `if a then b else false`; `a || b` ≡ `if a then true else b`.
            BinOp::And => {
                let cond = Box::new(self.lower_expr(lhs));
                let then = Box::new(self.lower_expr(rhs));
                let els = Box::new(CExpr::new(K::Lit(Lit::Bool(false)), Ty::bool()));
                CExpr::new(K::If { cond, then, els }, ty)
            }
            BinOp::Or => {
                let cond = Box::new(self.lower_expr(lhs));
                let then = Box::new(CExpr::new(K::Lit(Lit::Bool(true)), Ty::bool()));
                let els = Box::new(self.lower_expr(rhs));
                CExpr::new(K::If { cond, then, els }, ty)
            }
            // `x :: xs` builds a `Cons` cell (element `'a` and tail, neither scalar).
            BinOp::Cons => {
                let args = vec![self.lower_expr(lhs), self.lower_expr(rhs)];
                CExpr::new(
                    K::MakeData { tag: CONS_TAG, args, reuse: None, scalars: 0, niche: None },
                    ty,
                )
            }
            _ => self.failure(),
        }
    }

    /// Lowers `a < b` (and `<=`/`>`/`>=`): an Int/Float primitive, or structural
    /// `Compare` (returning `-1`/`0`/`1`) tested against `0`.
    fn lower_comparison(
        &mut self,
        op: BinOp,
        lhs: ExprId,
        rhs: ExprId,
        float: bool,
        ty: Ty,
    ) -> CExpr {
        let int_prim = match op {
            BinOp::Lt => Prim::IntLt,
            BinOp::Le => Prim::IntLe,
            BinOp::Gt => Prim::IntGt,
            _ => Prim::IntGe,
        };
        if matches!(self.ty_of(lhs), Ty::Con(Con::Int)) || self.ty_of(lhs) == Ty::Error {
            let args = vec![self.lower_expr(lhs), self.lower_expr(rhs)];
            return CExpr::new(K::Prim { op: int_prim, args }, ty);
        }
        if float {
            let fprim = match op {
                BinOp::Lt => Prim::FloatLt,
                BinOp::Le => Prim::FloatLe,
                BinOp::Gt => Prim::FloatGt,
                _ => Prim::FloatGe,
            };
            let args = vec![self.lower_expr(lhs), self.lower_expr(rhs)];
            return CExpr::new(K::Prim { op: fprim, args }, ty);
        }
        // Structural: `compare a b <op> 0`.
        let cmp = CExpr::new(
            K::Prim { op: Prim::Compare, args: vec![self.lower_expr(lhs), self.lower_expr(rhs)] },
            Ty::int(),
        );
        let zero = CExpr::new(K::Lit(Lit::Int(0)), Ty::int());
        CExpr::new(K::Prim { op: int_prim, args: vec![cmp, zero] }, ty)
    }

    /// Lower an explicit lambda or a local function with its complete arrow type.
    fn lower_lambda(&mut self, params: &[PatId], body: ExprId, ty: Ty) -> CExpr {
        let param_locals = self.parameter_slots(params);
        let body = self.parameter_body(params, &param_locals, body);
        self.lift_lambda(param_locals, body, ty)
    }

    /// Lifts a lambda (its parameters and lowered body) to a top-level function,
    /// computing its captures, and yields a `MakeClosure` at its position.
    fn lift_lambda(&mut self, params: Vec<LocalId>, body: CExpr, ty: Ty) -> CExpr {
        let captures = captures_of(&body, &params);
        // A non-capturing lambda needs no environment, so it lowers to a shared
        // static closure; a capturing one defaults to a heap cell (escape analysis
        // may later mark it `Stack`).
        let alloc = if captures.is_empty() { ClosureAlloc::Static } else { ClosureAlloc::Heap };
        let fn_id = self.push_fn(CoreFn { params, captures: captures.clone(), body });
        CExpr::new(K::MakeClosure { func: fn_id, captures, alloc }, ty)
    }

    /// Lowers `match scrutinee with | p -> b …` to a decision over the scrutinee:
    /// the value is bound once, then each arm is tried in order. A failed arm
    /// falls through to the next; exhaustiveness (checked in the type phase)
    /// guarantees the final fallthrough is unreachable.
    fn lower_match(&mut self, scrutinee: ExprId, arms: &[MatchArm], ty: Ty) -> CExpr {
        let sval = self.lower_expr(scrutinee);
        let sty = self.ty_of(scrutinee);
        let s = self.fresh_local();
        if self.tag_needs_header(&sty) {
            let tag = self.fresh_local();
            self.match_tags.insert(s, MatchTag { local: tag, niche: None, used: false });
        }
        let mut chain = CExpr::new(K::Error, ty.clone());
        for arm in arms.iter().rev() {
            let body = self.lower_expr(arm.body);
            chain = self.compile_arm(s, &sty, arm.pat, body, chain);
        }
        if let Some(observed) = self.match_tags.remove(&s)
            && observed.used
        {
            let value = CExpr::new(
                K::DataTag { base: Box::new(CExpr::new(K::Local(s), sty)), niche: observed.niche },
                Ty::int(),
            );
            chain = CExpr::new(
                K::Let { local: observed.local, value: Box::new(value), body: Box::new(chain) },
                ty.clone(),
            );
        }
        CExpr::new(K::Let { local: s, value: Box::new(sval), body: Box::new(chain) }, ty)
    }

    fn tag_needs_header(&self, ty: &Ty) -> bool {
        let mut head = ty;
        while let Ty::App(next, _) = head {
            head = next;
        }
        let Ty::Adt(adt) = head else { return false };
        let Some(file) = self.db.source_file(adt.file) else { return false };
        let decls = type_decls(self.db, file);
        let Some(info) = decls.type_named(adt.name) else { return false };
        // A single boxed tag, Lists and all-immediate enums are computed from
        // the value word. Sharing those cheap calculations can lengthen live ranges.
        info.ctors
            .iter()
            .filter_map(|name| decls.ctor(*name))
            .filter(|ctor| ctor.arity > 0)
            .take(2)
            .count()
            > 1
    }

    fn compile_arm(
        &mut self,
        local: LocalId,
        ty: &Ty,
        pat: PatId,
        body: CExpr,
        rest: CExpr,
    ) -> CExpr {
        if !matches!(
            rest.kind,
            K::Error
                | K::Local(_)
                | K::Lit(Lit::Unit | Lit::Bool(_) | Lit::Int(_) | Lit::Char(_) | Lit::Float(_))
        ) {
            let shape = pattern_shape(self.module, pat);
            if shape.tests > 1 {
                let test = self.compile_pattern(local, ty, pat, boolean(true), OnMiss::Test);
                let selected = if shape.binds {
                    self.compile_pattern(local, ty, pat, body, OnMiss::Bind)
                } else {
                    body
                };
                return OnMiss::Continue(rest).branch(test, selected);
            }
        }
        self.compile_pattern(local, ty, pat, body, OnMiss::Continue(rest))
    }

    fn pattern_local(&mut self, pat: PatId) -> LocalId {
        let Some(slot) = self.resolved.local_of(pat) else { return self.fresh_local() };
        self.alternative_locals.get(&slot).copied().unwrap_or(slot)
    }

    /// The guard established that at least one alternative matches. Choose
    /// the first such path and return its bindings in the same order on every
    /// path. Keep the continuation (including any further choices) outside
    /// the selection so independent alternatives never multiply its size.
    fn bind_alternatives(
        &mut self,
        value: LocalId,
        ty: &Ty,
        alts: &[PatId],
        binders: &[PatId],
        mut success: CExpr,
    ) -> CExpr {
        let types: Vec<_> =
            binders.iter().map(|&p| self.types.pat_type(p).cloned().unwrap_or(Ty::Error)).collect();
        let scalars = crate::ir::scalar_field_mask(types.iter());
        let mut choice = None;
        for &alt in alts.iter().rev() {
            let outer = std::mem::take(&mut self.alternative_locals);
            let mut args = Vec::with_capacity(binders.len());
            for (&pat, field_ty) in binders.iter().zip(&types) {
                let temp = self.fresh_local();
                if let Some(slot) = self.resolved.local_of(pat) {
                    self.alternative_locals.insert(slot, temp);
                }
                args.push(CExpr::new(K::Local(temp), field_ty.clone()));
            }
            let result = if args.len() == 1 {
                args.remove(0)
            } else {
                CExpr::new(
                    K::MakeData { tag: 0, args, reuse: None, scalars, niche: None },
                    Ty::Tuple(types.clone()),
                )
            };
            let selected = self.compile_pattern(value, ty, alt, result, OnMiss::Bind);
            self.alternative_locals = outer;
            choice = Some(match choice {
                None => selected,
                Some(rest) => {
                    let test = self.compile_pattern(value, ty, alt, boolean(true), OnMiss::Test);
                    OnMiss::Continue(rest).branch(test, selected)
                }
            });
        }
        let Some(choice) = choice else { return self.failure() };
        let result_ty = success.ty.clone();
        let local = if let [pat] = binders {
            self.pattern_local(*pat)
        } else {
            let tuple = self.fresh_local();
            for (i, (&pat, field_ty)) in binders.iter().zip(types).enumerate().rev() {
                let field = CExpr::new(
                    K::DataField {
                        base: Box::new(CExpr::new(K::Local(tuple), choice.ty.clone())),
                        index: FieldIndex::Const(i as u32),
                        scalar: i < 64 && scalars & (1 << i) != 0,
                        niche: None,
                    },
                    field_ty,
                );
                success = CExpr::new(
                    K::Let {
                        local: self.pattern_local(pat),
                        value: Box::new(field),
                        body: Box::new(success),
                    },
                    result_ty.clone(),
                );
            }
            tuple
        };
        CExpr::new(K::Let { local, value: Box::new(choice), body: Box::new(success) }, result_ty)
    }

    /// Compiles a single pattern match of `value_local` (whose **concrete** type is
    /// `value_ty`) against `pat`: on success it binds the pattern's variables and
    /// evaluates `success`; otherwise `fail`. `value_ty` is the scrutinee value's
    /// type (not the pattern's, whose field types are unsubstituted variables), so a
    /// scalar `Float` field is projected unboxed and decomposed types thread into
    /// sub-patterns.
    fn compile_pattern(
        &mut self,
        value_local: LocalId,
        value_ty: &Ty,
        pat: PatId,
        success: CExpr,
        fail: OnMiss,
    ) -> CExpr {
        let value = || CExpr::new(K::Local(value_local), value_ty.clone());
        let result_ty = success.ty.clone();
        match &self.module.pat(pat).kind {
            PatKind::Wildcard => success,
            PatKind::Error => {
                self.failed.set(true);
                success
            }
            PatKind::Var(_) => {
                if matches!(fail, OnMiss::Test) {
                    return success;
                }
                let local = self.pattern_local(pat);
                CExpr::new(
                    K::Let { local, value: Box::new(value()), body: Box::new(success) },
                    result_ty,
                )
            }
            PatKind::Paren(inner) => {
                let inner = *inner;
                self.compile_pattern(value_local, value_ty, inner, success, fail)
            }
            PatKind::Unit => success,
            PatKind::Bool(b) => self.test_lit(value(), Lit::Bool(*b), success, fail),
            PatKind::Int(raw) => {
                let Some(n) = crate::lit::decode_int(raw.as_str()) else {
                    return self.failure();
                };
                self.test_lit(value(), Lit::Int(n), success, fail)
            }
            PatKind::Float(raw) => {
                let bits = crate::lit::decode_float(raw.as_str());
                self.test_lit(value(), Lit::Float(bits), success, fail)
            }
            PatKind::String(raw) => {
                let bytes = crate::lit::decode_string(raw.as_str());
                self.test_lit(value(), Lit::Str(bytes), success, fail)
            }
            PatKind::Char(raw) => {
                let c = crate::lit::decode_char(raw.as_str()).unwrap_or('\0');
                self.test_lit(value(), Lit::Char(c), success, fail)
            }
            PatKind::Tuple(elems) => {
                let elems = elems.clone();
                // A tuple is structural: its element types (from the scrutinee) give
                // both the per-slot scalar-ness and the sub-pattern types.
                let elem_tys = tuple_elem_tys(value_ty, elems.len());
                let scalars = crate::ir::scalar_field_mask(elem_tys.iter());
                // Keep a wide structural type on the scrutinee binding only.
                let base = CExpr::new(K::Local(value_local), Ty::Error);
                self.compile_fields(base, &elems, &elem_tys, scalars, None, success, &fail)
            }
            PatKind::List(elems) => {
                // Once the spine has been checked, only project through the
                // last element that supplies a binding to the selected arm.
                let end = if matches!(fail, OnMiss::Bind) {
                    elems
                        .iter()
                        .rposition(|&p| pattern_shape(self.module, p).binds)
                        .map_or(0, |i| i + 1)
                } else {
                    elems.len()
                };
                let elems = elems[..end].to_vec();
                self.compile_list_pattern(value_local, value_ty, &elems, success, fail)
            }
            PatKind::Cons { head, tail } => {
                // A `Cons` cell's fields are the element (declared `'a`) and the tail,
                // neither a scalar slot; the element's concrete type threads on.
                let elem = list_elem_ty(value_ty);
                let fields = [*head, *tail];
                let tys = [elem, value_ty.clone()];
                let bind = self.compile_fields(value(), &fields, &tys, 0, None, success, &fail);
                self.test_tag(value_local, value_ty, CONS_TAG, None, bind, fail)
            }
            PatKind::Constructor { args, .. } => {
                let (tag, scalars) = match self.resolved.pat_res(pat) {
                    Some(Res::Ctor(ctor)) => {
                        (self.ctor_tag_arity(ctor).map_or(0, |(t, _)| t), self.ctor_scalars(ctor))
                    }
                    _ => (0, 0),
                };
                // A niche `Option` scrutinee carries its scheme so the tag test and
                // the `Some` projection use the niche encoding.
                let niche = self.niche_scheme(value_ty);
                let args = args.clone();
                // The constructor's field types are nominal; the bound patterns'
                // inferred types are the instantiated ones (used for sub-patterns).
                let tys: Vec<Ty> = args
                    .iter()
                    .map(|&a| self.types.pat_type(a).cloned().unwrap_or(Ty::Error))
                    .collect();
                let bind =
                    self.compile_fields(value(), &args, &tys, scalars, niche, success, &fail);
                self.test_tag(value_local, value_ty, tag, niche, bind, fail)
            }
            PatKind::Or(alts) => {
                let success = match self.resolved.or_binders.get(&pat) {
                    Some(binders) if !matches!(fail, OnMiss::Test) => {
                        self.bind_alternatives(value_local, value_ty, alts, binders, success)
                    }
                    _ => success,
                };
                if matches!(fail, OnMiss::Bind) {
                    return success;
                }
                let mut any = boolean(false);
                for &alt in alts.iter().rev() {
                    let test = self.compile_pattern(
                        value_local,
                        value_ty,
                        alt,
                        boolean(true),
                        OnMiss::Test,
                    );
                    any = OnMiss::Continue(any).branch(test, boolean(true));
                }
                fail.branch(any, success)
            }
            PatKind::As { pat: inner, .. } => {
                // Bind the alias name to the whole matched value, then match the
                // inner pattern against the same value.
                let inner = *inner;
                if matches!(fail, OnMiss::Test) {
                    return self.compile_pattern(value_local, value_ty, inner, success, fail);
                }
                let local = self.pattern_local(pat);
                let bound = CExpr::new(
                    K::Let { local, value: Box::new(value()), body: Box::new(success) },
                    result_ty,
                );
                self.compile_pattern(value_local, value_ty, inner, bound, fail)
            }
            PatKind::Record { fields, .. } => {
                let fields: Vec<(Symbol, PatId)> = fields.iter().map(|f| (f.name, f.pat)).collect();
                self.compile_record_pattern(value_local, value_ty, &fields, success, fail)
            }
        }
    }

    /// Compiles a record pattern: project each named field at its sorted
    /// index plus any offset evidence and match the sub-pattern.
    /// Records are single-shape, so there is no tag test.
    fn compile_record_pattern(
        &mut self,
        value_local: LocalId,
        value_ty: &Ty,
        fields: &[(Symbol, PatId)],
        success: CExpr,
        fail: OnMiss,
    ) -> CExpr {
        // The scrutinee's concrete record type gives the field offsets *and* their
        // resolved types (the pattern's own field types are unsubstituted variables).
        let Ty::Record(row) = value_ty else {
            return self.unsupported_row_poly(TextRange::default(), "record pattern");
        };
        let result_ty = success.ty.clone();
        let mut inner = success;
        for &(name, fpat) in fields.iter().rev() {
            if !fail.needs_field(self.module, fpat) {
                continue;
            }
            let Some(pos) = row.fields.iter().position(|(l, _)| *l == name) else {
                continue;
            };
            let base = u32::try_from(pos).unwrap_or(0);
            let index = match row.tail {
                RowEnd::Closed => FieldIndex::Const(base),
                RowEnd::Open(var) => {
                    let Some(&evidence) = self.evidence.get(&(var, name)) else {
                        return self.unsupported_row_poly(
                            self.module.pat(fpat).span,
                            "row-polymorphic record pattern",
                        );
                    };
                    FieldIndex::Dyn { base, evidence }
                }
            };
            // A record is structural, so its field type (from the scrutinee's row, not
            // the bound pattern's inferred type) decides the slot's scalar-ness —
            // robust even for an unused binder. Carry that type so the projection
            // flows unboxed and threads into a nested sub-pattern.
            let field_ty = row.fields[pos].1.clone();
            let scalar = field_is_scalar(&field_ty);
            let projection = || {
                CExpr::new(
                    K::DataField {
                        base: Box::new(CExpr::new(K::Local(value_local), Ty::Error)),
                        index,
                        scalar,
                        niche: None,
                    },
                    field_ty.clone(),
                )
            };
            match &self.module.pat(fpat).kind {
                PatKind::Wildcard => {}
                PatKind::Var(_) => {
                    let local = self.pattern_local(fpat);
                    inner = CExpr::new(
                        K::Let { local, value: Box::new(projection()), body: Box::new(inner) },
                        result_ty.clone(),
                    );
                }
                _ => {
                    let f = self.fresh_local();
                    let matched = self.compile_pattern(f, &field_ty, fpat, inner, fail.clone());
                    inner = CExpr::new(
                        K::Let { local: f, value: Box::new(projection()), body: Box::new(matched) },
                        result_ty.clone(),
                    );
                }
            }
        }
        inner
    }

    /// `if <value> = <lit> then success else fail`.
    fn test_lit(&mut self, value: CExpr, lit: Lit, success: CExpr, fail: OnMiss) -> CExpr {
        let lit = CExpr::new(K::Lit(lit), value.ty.clone());
        let cond = CExpr::new(K::Prim { op: Prim::Eq, args: vec![value, lit] }, Ty::bool());
        fail.branch(cond, success)
    }

    /// `if tag(value_local) = <tag> then success else fail`. `niche` is the
    /// scrutinee's niche scheme (non-`None` only for a niche `Option`), so the tag
    /// read can use the niche encoding.
    fn test_tag(
        &mut self,
        value_local: LocalId,
        value_ty: &Ty,
        tag: u32,
        niche: Option<crate::niche::NicheKind>,
        success: CExpr,
        fail: OnMiss,
    ) -> CExpr {
        if matches!(fail, OnMiss::Bind) {
            return success;
        }
        let read = if let Some(observed) = self.match_tags.get_mut(&value_local) {
            debug_assert!(!observed.used || observed.niche == niche);
            observed.used = true;
            observed.niche = niche;
            CExpr::new(K::Local(observed.local), Ty::int())
        } else {
            // A nested pattern can read a register returned by either arm
            // of a Result. Its binding then describes only the uniform word.
            // Keep the selected arm's type on this inspection.
            let base = Box::new(CExpr::new(K::Local(value_local), value_ty.clone()));
            CExpr::new(K::DataTag { base, niche }, Ty::int())
        };
        let tag_lit = CExpr::new(K::Lit(Lit::Int(i64::from(tag))), Ty::int());
        let cond = CExpr::new(K::Prim { op: Prim::Eq, args: vec![read, tag_lit] }, Ty::bool());
        fail.branch(cond, success)
    }

    /// Projects and matches each field of a data value, threading `success`
    /// through the fields and `fail` out of any sub-match. `field_tys` are the
    /// fields' concrete types (for the projection type and sub-pattern), and
    /// `scalars` marks which slots are a raw `f64` (bit `i` ⇒ field `i`): for an ADT
    /// the constructor's *declared* float fields (a polymorphic field instantiated
    /// to `Float` stays boxed); for a tuple the structural float fields. `niche` is
    /// the scrutinee's niche scheme (a niche `Option` `Some` projection).
    #[allow(clippy::too_many_arguments)]
    fn compile_fields(
        &mut self,
        base: CExpr,
        fields: &[PatId],
        field_tys: &[Ty],
        scalars: u64,
        niche: Option<crate::niche::NicheKind>,
        success: CExpr,
        fail: &OnMiss,
    ) -> CExpr {
        let result_ty = success.ty.clone();
        let mut inner = success;
        for (i, &fp) in fields.iter().enumerate().rev() {
            if !fail.needs_field(self.module, fp) {
                continue;
            }
            let index = u32::try_from(i).unwrap_or(0);
            // The slot's scalar-ness comes from `scalars` (a constructor's declared
            // float fields), which can differ from the instantiated field type. The
            // projection carries the field's concrete type so it flows unboxed; a
            // scalar slot is forced to `Float` so even an *unused* binder classifies
            // as a raw `f64` rather than a boxed read.
            let scalar = i < 64 && scalars & (1u64 << i) != 0;
            let field_ty = if scalar {
                Ty::Con(Con::Float)
            } else {
                field_tys.get(i).cloned().unwrap_or(Ty::Error)
            };
            let projection = || {
                CExpr::new(
                    K::DataField {
                        base: Box::new(base.clone()),
                        index: FieldIndex::Const(index),
                        scalar,
                        niche,
                    },
                    field_ty.clone(),
                )
            };
            match &self.module.pat(fp).kind {
                // A wildcard field needs no projection (the scrutinee's drop frees it).
                PatKind::Wildcard => {}
                PatKind::Var(_) => {
                    let local = self.pattern_local(fp);
                    inner = CExpr::new(
                        K::Let { local, value: Box::new(projection()), body: Box::new(inner) },
                        result_ty.clone(),
                    );
                }
                _ => {
                    let f = self.fresh_local();
                    let matched = self.compile_pattern(f, &field_ty, fp, inner, fail.clone());
                    inner = CExpr::new(
                        K::Let { local: f, value: Box::new(projection()), body: Box::new(matched) },
                        result_ty.clone(),
                    );
                }
            }
        }
        inner
    }

    /// Matches a list pattern `[p0, p1, …]` as nested `Cons`/`Nil`. `value_ty` is
    /// the list's concrete type, so a sub-pattern on an element gets its type.
    fn compile_list_pattern(
        &mut self,
        value_local: LocalId,
        value_ty: &Ty,
        elems: &[PatId],
        success: CExpr,
        fail: OnMiss,
    ) -> CExpr {
        let Some((&head, rest)) = elems.split_first() else {
            // `[]` matches the `Nil` tag.
            return self.test_tag(value_local, value_ty, NIL_TAG, None, success, fail);
        };
        let base = CExpr::new(K::Local(value_local), value_ty.clone());
        if matches!(fail, OnMiss::Bind) && rest.is_empty() {
            let elem = list_elem_ty(value_ty);
            return self.compile_fields(base, &[head], &[elem], 0, None, success, &fail);
        }
        // A `Cons` cell: head = field 0, tail matches the rest of the list.
        let tail_local = self.fresh_local();
        let tail_match =
            self.compile_list_pattern(tail_local, value_ty, rest, success, fail.clone());
        let result_ty = tail_match.ty.clone();
        let tail_bind = CExpr::new(
            K::Let {
                local: tail_local,
                value: Box::new(CExpr::new(
                    K::DataField {
                        base: Box::new(base.clone()),
                        index: FieldIndex::Const(1),
                        scalar: false,
                        niche: None,
                    },
                    value_ty.clone(),
                )),
                body: Box::new(tail_match),
            },
            result_ty,
        );
        // A list element (`'a`) is never a scalar slot; its concrete type threads on.
        let elem = list_elem_ty(value_ty);
        let head_bind = self.compile_fields(base, &[head], &[elem], 0, None, tail_bind, &fail);
        self.test_tag(value_local, value_ty, CONS_TAG, None, head_bind, fail)
    }

    fn lower_block(&mut self, stmts: &[fai_syntax::ast::LetStmt], tail: ExprId) -> CExpr {
        self.lower_stmts(stmts, tail)
    }

    fn lower_stmts(&mut self, stmts: &[fai_syntax::ast::LetStmt], tail: ExprId) -> CExpr {
        let Some((stmt, rest)) = stmts.split_first() else {
            return self.lower_expr(tail);
        };
        // A local function binding (`let f x = …`) binds a closure; a plain
        // `let v = …` binds its value.
        let value = if stmt.params.is_empty() {
            self.lower_expr(stmt.value)
        } else {
            // The RHS is just the body. Only the binder carries the arrows;
            // a nested closure may capture this local without another typed
            // use in the enclosing function to establish its representation.
            let function_ty = self.types.pat_type(stmt.pat).cloned().unwrap_or(Ty::Error);
            self.lower_lambda(&stmt.params, stmt.value, function_ty)
        };
        // A plain top-level function is an immortal closure, so copying its
        // name through a local alias can expose a direct call. A zero-argument
        // initializer can also return a function. Reading it may run effects
        // or trap, and the local binding must do that exactly once.
        if is_simple_binder(self.module, stmt.pat)
            && matches!(value.ty, Ty::Arrow(_, _, _))
            && let K::Global(def) = &value.kind
            && crate::abi_of(self.db, *def).register_abi
        {
            let def = *def;
            let local = self.param_local(stmt.pat);
            self.aliases.insert(local, def);
            return self.lower_stmts(rest, tail);
        }
        let body = self.lower_stmts(rest, tail);
        if self.emit_unsupported && crate::test_support::is_check(self.db, &value.ty) {
            let local = self.resolved.local_of(stmt.pat);
            let unused = matches!(self.module.pat(stmt.pat).kind, PatKind::Wildcard)
                || local.is_some_and(|local| !captures_of(&body, &[]).contains(&local));
            if unused {
                emit(self.db, Diagnostic::warning(
                    fai_diagnostics::DISCARDED_TEST_CHECK,
                    "this test check is discarded; return it or combine it with Expect.all/andThen".to_owned(),
                    self.span(self.module.expr(stmt.value).span),
                ));
            }
        }
        let ty = body.ty.clone();
        // A simple `let v = …`/`let _ = …` binds directly; a destructuring
        // `let (x, y) = …` (or any irrefutable pattern) matches the value, with an
        // unreachable failure branch.
        if is_simple_binder(self.module, stmt.pat) {
            let local = self.param_local(stmt.pat);
            CExpr::new(K::Let { local, value: Box::new(value), body: Box::new(body) }, ty)
        } else {
            // The destructured value's concrete type drives field scalar-ness.
            let s = self.fresh_local();
            let matched = self.compile_arm(s, &value.ty, stmt.pat, body, error_expr());
            CExpr::new(K::Let { local: s, value: Box::new(value), body: Box::new(matched) }, ty)
        }
    }
}

/// Whether a binding pattern is a plain variable or wildcard (so it binds a slot
/// directly, without destructuring).
fn is_simple_binder(module: &Module, pat: PatId) -> bool {
    match &module.pat(pat).kind {
        PatKind::Var(_) | PatKind::Wildcard => true,
        PatKind::Paren(inner) => is_simple_binder(module, *inner),
        _ => false,
    }
}

/// The interface at the head of a (possibly applied) type, if any.
fn interface_head(ty: &Ty) -> Option<InterfaceRef> {
    match ty {
        Ty::Interface(iref) => Some(*iref),
        Ty::App(f, _) => interface_head(f),
        _ => None,
    }
}

/// The first argument type of a function type `a -> …` (used to pick the Int vs
/// Float primitive when eta-expanding an operator value).
fn first_arg_ty(ty: &Ty) -> Option<&Ty> {
    match ty {
        Ty::Arrow(from, _, _) => Some(from),
        _ => None,
    }
}

/// The constant field offset (index) of `field` in a *monomorphic* (closed)
/// record type, or `None` for a row-polymorphic record (offset unknown).
fn record_field_index(ty: &Ty, field: Symbol) -> Option<u32> {
    if let Ty::Record(row) = ty
        && row.tail == RowEnd::Closed
    {
        return row
            .fields
            .iter()
            .position(|(l, _)| *l == field)
            .map(|i| u32::try_from(i).unwrap_or(0));
    }
    None
}

/// Whether a field of declared type `ty` is stored as a raw unboxed `f64` — a
/// monomorphic `Float`, not a type variable instantiated to `Float`.
fn field_is_scalar(ty: &Ty) -> bool {
    matches!(ty, Ty::Con(Con::Float))
}

/// The scalar bitmap of a record or tuple type: bit `i` set when field `i` (in
/// canonical layout order — records sorted by label, tuples positional) is
/// declared `Float`. Zero for any other type.
fn record_tuple_scalars(ty: &Ty) -> u64 {
    match ty {
        Ty::Tuple(elems) => crate::ir::scalar_field_mask(elems.iter()),
        Ty::Record(row) => crate::ir::scalar_field_mask(row.fields.iter().map(|(_, t)| t)),
        _ => 0,
    }
}

/// The element types of a tuple type, or `n` unknowns if `ty` is not a tuple.
fn tuple_elem_tys(ty: &Ty, n: usize) -> Vec<Ty> {
    match ty {
        Ty::Tuple(elems) if elems.len() == n => elems.clone(),
        _ => vec![Ty::Error; n],
    }
}

/// The element type of a `List 'a` type, or the unknown type otherwise.
fn list_elem_ty(ty: &Ty) -> Ty {
    match ty {
        Ty::App(head, elem) if matches!(head.as_ref(), Ty::Con(Con::List)) => (**elem).clone(),
        _ => Ty::Error,
    }
}

/// The captured variables of a lifted function: the free locals of its body that
/// are not its parameters. Returned sorted for determinism.
fn captures_of(body: &CExpr, params: &[LocalId]) -> Vec<LocalId> {
    let mut bound: FxHashSet<LocalId> = params.iter().copied().collect();
    let mut free = FxHashSet::default();
    collect_free(body, &mut bound, &mut free);
    let mut captures: Vec<LocalId> = free.into_iter().collect();
    captures.sort_by_key(|l| l.index());
    captures
}

/// Collects the free locals of `expr` (those not in `bound`).
fn collect_free(expr: &CExpr, bound: &mut FxHashSet<LocalId>, out: &mut FxHashSet<LocalId>) {
    match &expr.kind {
        K::Local(id) => {
            if !bound.contains(id) {
                out.insert(*id);
            }
        }
        K::MakeClosure { captures, .. } => {
            for c in captures {
                if !bound.contains(c) {
                    out.insert(*c);
                }
            }
        }
        K::Lit(_) | K::Global(_) | K::Error => {}
        K::Prim { args, .. } | K::Foreign { args, .. } => {
            for a in args {
                collect_free(a, bound, out);
            }
        }
        K::MakeData { args, .. } => {
            for a in args {
                collect_free(a, bound, out);
            }
        }
        K::DataTag { base, .. } => collect_free(base, bound, out),
        K::DataField { base, index, .. } => {
            collect_free(base, bound, out);
            // A row-polymorphic field projection reads an offset-evidence local
            // embedded in the field descriptor (not a child expression). A lambda
            // that projects such a field must capture that evidence, so count it
            // free here too — otherwise the lifted lambda reads a stale slot.
            if let FieldIndex::Dyn { evidence, .. } = index
                && !bound.contains(evidence)
            {
                out.insert(*evidence);
            }
        }
        // Lowering runs before reference counting inserts reuse tokens, so `reuse`
        // is always empty here.
        K::App { func, args, .. } => {
            collect_free(func, bound, out);
            for a in args {
                collect_free(a, bound, out);
            }
        }
        K::If { cond, then, els } => {
            collect_free(cond, bound, out);
            collect_free(then, bound, out);
            collect_free(els, bound, out);
        }
        K::Let { local, value, body } => {
            collect_free(value, bound, out);
            let fresh = bound.insert(*local);
            collect_free(body, bound, out);
            if fresh {
                bound.remove(local);
            }
        }
        // Spread/LetMany are inserted after lowering (by the SROA pass); handled
        // defensively for exhaustiveness.
        K::Spread { components } => {
            for c in components {
                collect_free(c, bound, out);
            }
        }
        K::LetMany { locals, value, body } => {
            collect_free(value, bound, out);
            let fresh: Vec<bool> = locals.iter().map(|l| bound.insert(*l)).collect();
            collect_free(body, bound, out);
            for (l, &f) in locals.iter().zip(&fresh) {
                if f {
                    bound.remove(l);
                }
            }
        }
        K::Dup { local, body } | K::Drop { local, body } => {
            if !bound.contains(local) {
                out.insert(*local);
            }
            collect_free(body, bound, out);
        }
        // The following are inserted after lowering (reset/reuse and the tail-call
        // transform), so they never reach here; handled defensively for
        // exhaustiveness.
        K::Reset { value, body, .. } => {
            collect_free(value, bound, out);
            collect_free(body, bound, out);
        }
        K::FreeReuse { body, .. } => collect_free(body, bound, out),
        K::Join { params, body } => {
            let fresh: Vec<LocalId> = params.iter().copied().filter(|p| bound.insert(*p)).collect();
            collect_free(body, bound, out);
            for p in fresh {
                bound.remove(&p);
            }
        }
        K::Recur { args } => {
            for a in args {
                collect_free(a, bound, out);
            }
        }
        K::HoleStart { hole, body } => {
            let fresh = bound.insert(*hole);
            collect_free(body, bound, out);
            if fresh {
                bound.remove(hole);
            }
        }
        K::HoleFill { hole, cell, .. } => {
            if !bound.contains(hole) {
                out.insert(*hole);
            }
            collect_free(cell, bound, out);
        }
        K::HoleClose { hole, base } => {
            if !bound.contains(hole) {
                out.insert(*hole);
            }
            collect_free(base, bound, out);
        }
    }
}
