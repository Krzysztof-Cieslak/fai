//! Exhaustiveness and redundancy checking for `match`, via Maranget's
//! usefulness algorithm.
//!
//! A `match` is exhaustive iff a fresh wildcard row is *not* useful against the
//! matrix of its arm patterns (no value escapes every arm). An arm is redundant
//! iff its pattern is *not* useful against the arms above it. The algorithm needs
//! each column's type to know a constructor set is complete, so column types are
//! threaded alongside the pattern matrix.

use std::rc::Rc;

use fai_db::{Db, SourceFile, emit};
use fai_diagnostics::Diagnostic;
use fai_resolve::{Res, ResolvedBodies, resolve, type_decls};
use fai_span::Span;
use fai_syntax::ast::{ExprId, ExprKind, ItemKind, MatchArm, Module, PatId, PatKind};
use rustc_hash::FxHashMap;

use crate::infer::{InferCtx, SolveTy};
use crate::ty::{Con, RowEnd, Ty, TyVarId};
use crate::{NON_EXHAUSTIVE_MATCH, UNREACHABLE_ARM, body_types, contract_body_types};

/// The built-in `List` constructor tags.
const NIL_TAG: i64 = 0;
const CONS_TAG: i64 = 1;

#[cfg(test)]
thread_local! {
    pub(crate) static PEAK_MATRIX_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A finite-domain constructor key (used for coverage/completeness).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ConKey {
    /// A tagged constructor (ADT variant, list `Nil`/`Cons`, `Bool`).
    Tag(i64),
    /// A tuple of the given arity.
    Tuple,
    /// A structural record, with fields in canonical label order.
    Record,
    /// The unit value.
    Unit,
}

/// An internal pattern for the usefulness algorithm.
#[derive(Debug, Clone, PartialEq, Eq)]
enum IPat {
    Wild,
    Con { key: ConKey, args: Vec<IPat> },
    Lit(LiteralKey),
    Or(Vec<IPat>),
}

impl IPat {
    /// Alternatives are flattened only at their own position. The fields of
    /// a constructor stay intact until specialization reaches their columns.
    fn alternatives(&self) -> &[Self] {
        match self {
            Self::Or(alts) => alts,
            _ => std::slice::from_ref(self),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LiteralKey {
    Int(i64),
    Float(u64),
    String(Vec<u8>),
    Char(char),
    Invalid(PatId),
}

/// One constructor of a type's complete signature.
#[derive(Debug, Clone)]
struct SigCtor {
    key: ConKey,
    /// A display name for witnesses (e.g. `Some`, `Cons`).
    name: String,
    /// Field types, in order (for the sub-columns after specialization).
    fields: Vec<Ty>,
}

/// A type's constructor signature.
enum Sig {
    /// A finite, enumerable set of constructors.
    Finite(Vec<SigCtor>),
    /// An effectively infinite domain (numeric/string/char literals, or an
    /// unknown type) — only a wildcard is exhaustive.
    Infinite,
}

/// Checks every `match` in `file`'s definitions and contracts for exhaustiveness
/// and redundancy.
pub fn check_matches(db: &dyn Db, file: SourceFile) {
    let parsed = fai_syntax::parse(db, file);
    let module = &parsed.module;
    let resolved = resolve(db, file);
    let mut scope: Vec<fai_syntax::Symbol> = Vec::new();
    check_matches_in(db, file, module, &resolved, &mut scope, &module.roots);
    for (ordinal, item) in module.contracts().enumerate() {
        let (ItemKind::Example { body } | ItemKind::Forall { body, .. }) = &item.kind else {
            continue;
        };
        let types = contract_body_types(db, file, ordinal);
        let mut cx = MatchChecker { db, file, module, resolved: &resolved, types: &types };
        cx.walk(*body);
    }
}

/// Checks the `match`es of one module scope's bindings (by their qualified
/// names, so `body_types` is keyed correctly), recursing into nested modules.
fn check_matches_in(
    db: &dyn Db,
    file: SourceFile,
    module: &Module,
    resolved: &ResolvedBodies,
    scope: &mut Vec<fai_syntax::Symbol>,
    items: &[fai_syntax::ast::ItemId],
) {
    for &id in items {
        match &module.items[id.index()].kind {
            ItemKind::Binding { name, params, body, .. } => {
                let qual = fai_resolve::qualify(scope, *name);
                let body = *body;
                let types = body_types(db, file, qual);
                let mut cx = MatchChecker { db, file, module, resolved, types: &types };
                cx.parameters(params);
                cx.walk(body);
            }
            ItemKind::Module { name, body } => {
                scope.push(*name);
                check_matches_in(db, file, module, resolved, scope, body);
                scope.pop();
            }
            _ => {}
        }
    }
}

struct MatchChecker<'a> {
    db: &'a dyn Db,
    file: SourceFile,
    module: &'a Module,
    resolved: &'a ResolvedBodies,
    types: &'a crate::query::BodyTypes,
}

impl MatchChecker<'_> {
    /// A parameter has no following arm. Require its pattern to cover the
    /// whole argument type, including nested fields and alternatives.
    fn parameters(&self, params: &[PatId]) {
        for &pat in params {
            let node = self.module.pat(pat);
            if matches!(
                node.kind,
                PatKind::Var(_) | PatKind::Wildcard | PatKind::Unit | PatKind::Error
            ) {
                continue;
            }
            let Some(ty) = self.types.pat_type(pat) else { continue };
            let matrix = [vec![self.lower_pat(pat)]];
            if self.useful(&matrix, &[IPat::Wild], std::slice::from_ref(ty)) {
                emit(
                    self.db,
                    Diagnostic::error(
                        NON_EXHAUSTIVE_MATCH,
                        "this parameter pattern does not cover every case",
                        Span::new(self.file.source(self.db), node.span),
                    )
                    .with_help("bind a variable and handle the alternatives with `match`"),
                );
            }
        }
    }

    /// Recursively visits expressions, checking each `match`.
    fn walk(&mut self, expr: ExprId) {
        match &self.module.expr(expr).kind {
            ExprKind::Match { scrutinee, arms } => {
                self.check_match(*scrutinee, arms);
                self.walk(*scrutinee);
                for arm in arms {
                    self.walk(arm.body);
                }
            }
            ExprKind::App { func, arg } => {
                self.walk(*func);
                self.walk(*arg);
            }
            ExprKind::Infix { op, lhs, rhs } => {
                self.walk(*op);
                self.walk(*lhs);
                self.walk(*rhs);
            }
            ExprKind::Prefix { op, operand } => {
                self.walk(*op);
                self.walk(*operand);
            }
            ExprKind::Paren(operand) => self.walk(*operand),
            ExprKind::If { cond, then_branch, else_branch } => {
                self.walk(*cond);
                self.walk(*then_branch);
                self.walk(*else_branch);
            }
            ExprKind::Lambda { params, body } => {
                self.parameters(params);
                self.walk(*body);
            }
            ExprKind::Field { base, .. } => self.walk(*base),
            ExprKind::Block { stmts, tail } => {
                for stmt in stmts {
                    self.parameters(&stmt.params);
                    self.walk(stmt.value);
                }
                self.walk(*tail);
            }
            ExprKind::Tuple(xs) | ExprKind::List(xs) | ExprKind::Array(xs) => {
                xs.iter().for_each(|&x| self.walk(x));
            }
            ExprKind::Record(fields) => {
                fields.iter().for_each(|field| self.walk(field.value));
            }
            ExprKind::RecordUpdate { base, fields } => {
                self.walk(*base);
                fields.iter().for_each(|field| self.walk(field.value));
            }
            ExprKind::Instance { methods, .. } => {
                for method in methods {
                    self.parameters(&method.params);
                    self.walk(method.body);
                }
            }
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::String(_)
            | ExprKind::Char(_)
            | ExprKind::Var(_)
            | ExprKind::Unit
            | ExprKind::Error => {}
        }
    }

    fn check_match(&mut self, scrutinee: ExprId, arms: &[MatchArm]) {
        let scrutinee_ty = self.types.get(scrutinee).cloned().unwrap_or(Ty::Error);

        // Keep one row per arm. Expanding every independent choice up front
        // would require the Cartesian product of the fields' alternatives.
        let mut matrix: Vec<Vec<IPat>> = Vec::new();
        for arm in arms {
            let row = vec![self.lower_pat(arm.pat)];
            if !self.useful(&matrix, &row, std::slice::from_ref(&scrutinee_ty)) {
                emit(
                    self.db,
                    Diagnostic::error(
                        UNREACHABLE_ARM,
                        "this match arm is unreachable",
                        Span::new(self.file.source(self.db), arm.span),
                    ),
                );
            }
            matrix.push(row);
        }

        // Exhaustiveness: a wildcard row is useful iff some value escapes.
        if self.useful(&matrix, &[IPat::Wild], std::slice::from_ref(&scrutinee_ty)) {
            let span = self.module.expr(scrutinee).span;
            let help = self.missing_hint(&matrix, &scrutinee_ty);
            emit(
                self.db,
                Diagnostic::error(
                    NON_EXHAUSTIVE_MATCH,
                    "this match does not cover every case",
                    Span::new(self.file.source(self.db), span),
                )
                .with_help(help),
            );
        }
    }

    /// A help message naming the missing top-level constructors, when the
    /// scrutinee is a finite type with some constructor unhandled.
    fn missing_hint(&self, matrix: &[Vec<IPat>], scrutinee_ty: &Ty) -> String {
        if let Sig::Finite(ctors) = self.signature_of(scrutinee_ty) {
            let present = head_keys(matrix);
            let missing: Vec<&str> = ctors
                .iter()
                .filter(|c| !present.contains(&c.key))
                .map(|c| c.name.as_str())
                .collect();
            if !missing.is_empty() {
                return format!("add arms for: {}", missing.join(", "));
            }
        }
        "add the missing arms, or a `_` catch-all".to_owned()
    }

    /// Lowers a surface pattern to an [`IPat`]: list literals desugar to
    /// `Cons`/`Nil`, constructor tags come from resolution, and record fields
    /// align with the inferred scrutinee shape.
    fn lower_pat(&self, pat: PatId) -> IPat {
        match &self.module.pat(pat).kind {
            PatKind::Var(_) | PatKind::Wildcard | PatKind::Error => IPat::Wild,
            PatKind::Unit => IPat::Con { key: ConKey::Unit, args: Vec::new() },
            PatKind::Paren(inner) => self.lower_pat(*inner),
            // An as-pattern covers exactly what its inner pattern covers.
            PatKind::As { pat: inner, .. } => self.lower_pat(*inner),
            PatKind::Bool(b) => IPat::Con { key: ConKey::Tag(i64::from(*b)), args: Vec::new() },
            PatKind::Int(s) => IPat::Lit(
                fai_syntax::decode_int_literal(s.as_str())
                    .map(LiteralKey::Int)
                    .unwrap_or(LiteralKey::Invalid(pat)),
            ),
            PatKind::Float(s) => IPat::Lit(
                fai_syntax::decode_float_literal(s.as_str())
                    .map(LiteralKey::Float)
                    .unwrap_or(LiteralKey::Invalid(pat)),
            ),
            PatKind::String(s) => IPat::Lit(
                fai_syntax::decode_string_literal(s.as_str())
                    .map(LiteralKey::String)
                    .unwrap_or(LiteralKey::Invalid(pat)),
            ),
            PatKind::Char(s) => IPat::Lit(
                fai_syntax::decode_char_literal(s.as_str())
                    .map(LiteralKey::Char)
                    .unwrap_or(LiteralKey::Invalid(pat)),
            ),
            PatKind::Tuple(elems) => IPat::Con {
                key: ConKey::Tuple,
                args: elems.iter().map(|&e| self.lower_pat(e)).collect(),
            },
            PatKind::Cons { head, tail } => IPat::Con {
                key: ConKey::Tag(CONS_TAG),
                args: vec![self.lower_pat(*head), self.lower_pat(*tail)],
            },
            PatKind::List(elems) => {
                let mut list = IPat::Con { key: ConKey::Tag(NIL_TAG), args: Vec::new() };
                for &e in elems.iter().rev() {
                    list = IPat::Con {
                        key: ConKey::Tag(CONS_TAG),
                        args: vec![self.lower_pat(e), list],
                    };
                }
                list
            }
            PatKind::Constructor { args, .. } => {
                // An unresolved constructor (a typo, or one whose declaration is
                // missing) has no known tag or arity. Lowering it to tag 0 would
                // collide with the real first constructor while carrying a
                // different field count, leaving an arity-inconsistent matrix row.
                // The unbound name is already reported; treat the pattern as a
                // distinct, unmatchable value (as invalid records are below) so
                // it neither claims coverage nor corrupts the matrix.
                let Some((tag, arity)) = self.ctor_tag_arity(pat) else {
                    return IPat::Lit(LiteralKey::Invalid(pat));
                };
                // Normalize to the declared arity; an arity error is reported by
                // type checking, and keeping the matrix consistent avoids panics.
                let mut sub: Vec<IPat> = args.iter().map(|&a| self.lower_pat(a)).collect();
                sub.resize(arity, IPat::Wild);
                IPat::Con { key: ConKey::Tag(i64::from(tag)), args: sub }
            }
            PatKind::Or(alts) => {
                let mut choices = Vec::new();
                for &alt in alts {
                    match self.lower_pat(alt) {
                        IPat::Wild => return IPat::Wild,
                        IPat::Or(inner) => choices.extend(inner),
                        other => choices.push(other),
                    }
                }
                // A column like `Left x | Right x` covers the complete type.
                // Collapsing it avoids revisiting the same suffix per tag.
                if let Some(ty) = self.types.pat_type(pat)
                    && let Sig::Finite(ctors) = self.signature_of(ty)
                    && !ctors.is_empty()
                    && ctors.iter().all(|ctor| {
                        choices.iter().any(|choice| {
                            matches!(choice, IPat::Con { key, args } if *key == ctor.key
                            && args.len() == ctor.fields.len()
                            && args.iter().all(|p| matches!(p, IPat::Wild)))
                        })
                    })
                {
                    IPat::Wild
                } else {
                    IPat::Or(choices)
                }
            }
            PatKind::Record { fields, open } => {
                let invalid = || IPat::Lit(LiteralKey::Invalid(pat));
                let Some(Ty::Record(row)) = self.types.pat_type(pat) else {
                    return invalid();
                };
                if !open && (row.tail != RowEnd::Closed || row.fields.len() != fields.len()) {
                    return invalid();
                }
                let mut by_name: FxHashMap<_, _> =
                    fields.iter().map(|field| (field.name, field.pat)).collect();
                if by_name.len() != fields.len() {
                    return invalid();
                }
                // Open patterns ignore omitted fields and the unknown row tail.
                // All arms use the same inferred shape, regardless of written
                // field order or which subset an open pattern mentions.
                let args = row
                    .fields
                    .iter()
                    .map(|(name, _)| {
                        by_name.remove(name).map_or(IPat::Wild, |field| self.lower_pat(field))
                    })
                    .collect();
                if !by_name.is_empty() {
                    return invalid();
                }
                IPat::Con { key: ConKey::Record, args }
            }
        }
    }

    /// The declared `(tag, arity)` of a resolved constructor pattern, or `None`
    /// when the constructor is unresolved or has no declaration (so the matrix
    /// must not treat it as a real, tag-bearing constructor).
    fn ctor_tag_arity(&self, pat: PatId) -> Option<(u32, usize)> {
        let Some(Res::Ctor(ctor)) = self.resolved.pat_res(pat) else { return None };
        let decls = type_decls(self.db, self.ctor_file(ctor.file));
        let info = decls.ctor(ctor.name)?;
        Some((info.tag, info.arity))
    }

    fn ctor_file(&self, file: fai_span::SourceId) -> SourceFile {
        self.db.source_file(file).unwrap_or(self.file)
    }

    /// Whether `q` (a single-row pattern vector) is useful against `matrix`.
    fn useful(&self, matrix: &[Vec<IPat>], q: &[IPat], col_types: &[Ty]) -> bool {
        #[cfg(test)]
        PEAK_MATRIX_ROWS.with(|peak| peak.set(peak.get().max(matrix.len())));
        // Base case: no columns. Useful iff the matrix has no rows.
        let Some((head, rest)) = q.split_first() else {
            return matrix.is_empty();
        };
        let rest_types = &col_types[1..];
        match head {
            IPat::Or(_)
                if matrix
                    .iter()
                    .any(|row| row == q || row.iter().all(|p| matches!(p, IPat::Wild))) =>
            {
                false
            }
            IPat::Or(alts) => alts.iter().any(|alt| {
                let mut q2 = vec![alt.clone()];
                q2.extend_from_slice(rest);
                self.useful(matrix, &q2, col_types)
            }),
            IPat::Con { key, args } => {
                let spec = Self::specialize(matrix, key, args.len());
                let mut q2 = args.clone();
                q2.extend_from_slice(rest);
                let field_types = self.ctor_field_types(&col_types[0], key, args.len());
                let mut types2 = field_types;
                types2.extend_from_slice(rest_types);
                self.useful(&spec, &q2, &types2)
            }
            IPat::Lit(value) => {
                let spec = Self::specialize_lit(matrix, value);
                self.useful(&spec, rest, rest_types)
            }
            IPat::Wild => self.useful_wild(matrix, rest, col_types),
        }
    }

    /// The wildcard case: if the first column's constructors form a complete
    /// signature, a value escapes only if it escapes under some constructor;
    /// otherwise it escapes via a missing constructor (the default matrix).
    fn useful_wild(&self, matrix: &[Vec<IPat>], rest: &[IPat], col_types: &[Ty]) -> bool {
        match self.signature_of(&col_types[0]) {
            Sig::Finite(ctors) => {
                let present = head_keys(matrix);
                let complete = ctors.iter().all(|c| present.contains(&c.key));
                if complete {
                    ctors.iter().any(|c| {
                        let spec = Self::specialize(matrix, &c.key, c.fields.len());
                        let mut q2 = vec![IPat::Wild; c.fields.len()];
                        q2.extend_from_slice(rest);
                        let mut types2 = c.fields.clone();
                        types2.extend_from_slice(&col_types[1..]);
                        self.useful(&spec, &q2, &types2)
                    })
                } else {
                    self.useful(&default_matrix(matrix), rest, &col_types[1..])
                }
            }
            Sig::Infinite => self.useful(&default_matrix(matrix), rest, &col_types[1..]),
        }
    }

    /// Specialization `S(c, matrix)`: keep rows whose first pattern is `c` (with
    /// its arguments) or a wildcard (expanded to `arity` wildcards).
    fn specialize(matrix: &[Vec<IPat>], key: &ConKey, arity: usize) -> Vec<Vec<IPat>> {
        let mut out = Vec::new();
        for row in matrix {
            // A row shorter than the column being matched can only come from an
            // already-reported ill-typed pattern (e.g. a wrong-arity constructor
            // or tuple). Skip it rather than panic.
            let Some((head, rest)) = row.split_first() else { continue };
            let start = out.len();
            for alt in head.alternatives() {
                let mut new = match alt {
                    IPat::Con { key: k, args } if k == key => args.clone(),
                    IPat::Wild => vec![IPat::Wild; arity],
                    _ => continue,
                };
                new.extend_from_slice(rest);
                if !out[start..].contains(&new) {
                    out.push(new);
                }
            }
        }
        out
    }

    /// Literal specialization: rows with the same literal, or a wildcard.
    fn specialize_lit(matrix: &[Vec<IPat>], value: &LiteralKey) -> Vec<Vec<IPat>> {
        let mut out = Vec::new();
        for row in matrix {
            // A row shorter than the column being matched can only come from an
            // already-reported ill-typed pattern (e.g. a wrong-arity constructor
            // or tuple). Skip it rather than panic.
            let Some((head, rest)) = row.split_first() else { continue };
            if head
                .alternatives()
                .iter()
                .any(|alt| matches!(alt, IPat::Wild) || matches!(alt, IPat::Lit(v) if v == value))
            {
                out.push(rest.to_vec());
            }
        }
        out
    }

    /// The complete constructor signature of a type, if finite.
    fn signature_of(&self, ty: &Ty) -> Sig {
        let (head, args) = peel_ty(ty);
        match head {
            Ty::Con(Con::Bool) => Sig::Finite(vec![
                SigCtor { key: ConKey::Tag(0), name: "false".into(), fields: Vec::new() },
                SigCtor { key: ConKey::Tag(1), name: "true".into(), fields: Vec::new() },
            ]),
            Ty::Con(Con::List) => {
                let elem = args.first().cloned().unwrap_or(Ty::Error);
                Sig::Finite(vec![
                    SigCtor { key: ConKey::Tag(NIL_TAG), name: "[]".into(), fields: Vec::new() },
                    SigCtor {
                        key: ConKey::Tag(CONS_TAG),
                        name: "_ :: _".into(),
                        fields: vec![elem.clone(), Ty::list(elem)],
                    },
                ])
            }
            Ty::Unit => Sig::Finite(vec![SigCtor {
                key: ConKey::Unit,
                name: "()".into(),
                fields: Vec::new(),
            }]),
            Ty::Tuple(elems) => Sig::Finite(vec![SigCtor {
                key: ConKey::Tuple,
                name: "(…)".into(),
                fields: elems.clone(),
            }]),
            Ty::Record(row) => Sig::Finite(vec![SigCtor {
                key: ConKey::Record,
                name: "{ … }".into(),
                fields: row.fields.iter().map(|(_, ty)| ty.clone()).collect(),
            }]),
            Ty::Adt(adt) => {
                let file = self.ctor_file(adt.file);
                let decls = type_decls(self.db, file);
                let Some(info) = decls.type_named(adt.name) else { return Sig::Infinite };
                // An alias left nominal by type lowering has an abstract
                // representation. Its absent constructors do not make it empty:
                // only a catch-all can establish coverage without inspecting it.
                if info.is_alias {
                    return Sig::Infinite;
                }
                let ctors = info
                    .ctors
                    .iter()
                    .filter_map(|cname| {
                        let cinfo = decls.ctor(*cname)?;
                        Some(SigCtor {
                            key: ConKey::Tag(i64::from(cinfo.tag)),
                            name: cname.as_str().to_owned(),
                            fields: self.ctor_field_types(
                                ty,
                                &ConKey::Tag(i64::from(cinfo.tag)),
                                cinfo.arity,
                            ),
                        })
                    })
                    .collect();
                Sig::Finite(ctors)
            }
            // Int/Float/String/Char/Runtime/var/error: not finitely enumerable.
            _ => Sig::Infinite,
        }
    }

    /// The field types of a constructor at a given (applied) scrutinee type. For
    /// the built-in finite types the fields follow directly; for ADTs the
    /// constructor scheme is instantiated and unified against the scrutinee type.
    fn ctor_field_types(&self, ty: &Ty, key: &ConKey, arity: usize) -> Vec<Ty> {
        let (head, args) = peel_ty(ty);
        match (head, key) {
            (Ty::Con(Con::List), ConKey::Tag(t)) if *t == CONS_TAG => {
                let elem = args.first().cloned().unwrap_or(Ty::Error);
                vec![elem.clone(), Ty::list(elem)]
            }
            (Ty::Tuple(elems), ConKey::Tuple) => elems.clone(),
            (Ty::Record(row), ConKey::Record) => {
                row.fields.iter().map(|(_, ty)| ty.clone()).collect()
            }
            (Ty::Adt(adt), ConKey::Tag(tag)) => {
                let file = self.ctor_file(adt.file);
                let decls = type_decls(self.db, file);
                let cname = decls
                    .ctors
                    .values()
                    .find(|c| i64::from(c.tag) == *tag && c.adt == adt.name)
                    .map(|c| c.name);
                match cname.and_then(|n| {
                    crate::query::constructor_scheme_observed(self.db, file, n, Some(self.file))
                }) {
                    Some(scheme) => instantiate_fields(&scheme, ty, arity),
                    None => vec![Ty::Error; arity],
                }
            }
            _ => vec![Ty::Error; arity],
        }
    }
}

/// The default matrix `D(matrix)`: rows with a wildcard first pattern, tails kept.
fn default_matrix(matrix: &[Vec<IPat>]) -> Vec<Vec<IPat>> {
    let mut out = Vec::new();
    for row in matrix {
        if let Some((IPat::Wild, rest)) = row.split_first() {
            out.push(rest.to_vec());
        }
    }
    out
}

/// The set of finite-constructor keys appearing in the matrix's first column.
fn head_keys(matrix: &[Vec<IPat>]) -> Vec<ConKey> {
    let mut keys = Vec::new();
    for row in matrix {
        if let Some(first) = row.first() {
            collect_keys(first, &mut keys);
        }
    }
    keys
}

fn collect_keys(pat: &IPat, out: &mut Vec<ConKey>) {
    match pat {
        IPat::Con { key, .. } => {
            if !out.contains(key) {
                out.push(key.clone());
            }
        }
        IPat::Or(alts) => alts.iter().for_each(|a| collect_keys(a, out)),
        _ => {}
    }
}

/// Peels a type application spine into its head and arguments.
fn peel_ty(ty: &Ty) -> (Ty, Vec<Ty>) {
    let mut args = Vec::new();
    let mut cur = ty.clone();
    while let Ty::App(f, a) = cur {
        args.push((*a).clone());
        cur = (*f).clone();
    }
    args.reverse();
    (cur, args)
}

/// Instantiates a constructor scheme and unifies its result with `ty` to recover
/// the field types at that scrutinee type.
fn instantiate_fields(scheme: &crate::ty::Scheme, ty: &Ty, arity: usize) -> Vec<Ty> {
    let mut cx = InferCtx::new();
    let ctor = cx.instantiate(scheme);
    let mut cur = ctor;
    let mut fields = Vec::new();
    for _ in 0..arity {
        match cx.resolve_shallow(&cur) {
            SolveTy::Arrow(from, to, _) => {
                fields.push(Rc::unwrap_or_clone(from));
                cur = Rc::unwrap_or_clone(to);
            }
            _ => break,
        }
    }
    let scrutinee = ty_to_solve(&mut cx, ty);
    let _ = cx.unify(&cur, &scrutinee);
    let reified: Vec<Ty> = fields.iter().map(|f| cx.reify(f)).collect();
    if reified.len() == arity { reified } else { vec![Ty::Error; arity] }
}

/// Converts a reified type to a solver type, mapping each variable to a fresh
/// solver variable (consistently).
fn ty_to_solve(cx: &mut InferCtx, ty: &Ty) -> SolveTy {
    let mut order: Vec<TyVarId> = Vec::new();
    collect_ty_vars(ty, &mut order);
    let scheme = crate::ty::Scheme::new(order, ty.clone());
    cx.instantiate(&scheme)
}

fn collect_ty_vars(ty: &Ty, out: &mut Vec<TyVarId>) {
    match ty {
        Ty::Var(v) => {
            if !out.contains(v) {
                out.push(*v);
            }
        }
        Ty::App(f, a) | Ty::Arrow(f, a, _) => {
            collect_ty_vars(f, out);
            collect_ty_vars(a, out);
        }
        Ty::Tuple(elems) => elems.iter().for_each(|e| collect_ty_vars(e, out)),
        Ty::Record(row) => row.fields.iter().for_each(|(_, t)| collect_ty_vars(t, out)),
        Ty::Con(_) | Ty::Adt(_) | Ty::Interface(_) | Ty::EffectArg(_) | Ty::Unit | Ty::Error => {}
    }
}
