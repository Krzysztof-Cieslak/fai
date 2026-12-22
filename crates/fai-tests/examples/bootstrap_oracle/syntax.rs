//! Flat, file-local syntax observations. Symbols are compared by spelling.

use fai_diagnostics::{Diagnostic, Severity};
use fai_span::{SourceId, TextRange};
use fai_syntax::ast::{
    ExprKind as E, FieldInit, ItemKind as I, Module, PatId, PatKind as P, RowTail, TypeDef, TypeId,
    TypeKind as T,
};
use fai_syntax::{Symbol, Token, layout, lex, parse_module};
use serde_json::{Value, json};

fn span(range: TextRange) -> [u32; 2] {
    [range.start().raw(), range.end().raw()]
}

fn diagnostics(diags: &[Diagnostic]) -> Vec<Value> {
    diags
        .iter()
        .map(|d| json!([d.code.as_str(), d.severity.as_str(), span(d.primary.range()), d.message]))
        .collect()
}

fn tokens(input: &[Token]) -> Vec<Value> {
    input.iter().map(|t| json!([format!("{:?}", t.kind), span(t.range)])).collect()
}

fn names(symbols: &[Symbol]) -> Vec<&'static str> {
    symbols.iter().map(|s| s.as_str()).collect()
}

fn tail(t: RowTail) -> Value {
    match t {
        RowTail::Closed => Value::Null,
        RowTail::Open => json!("_"),
        RowTail::Named(s) => json!(s.as_str()),
    }
}

fn patterns(ids: &[PatId]) -> Vec<usize> {
    ids.iter().map(|p| p.index()).collect()
}

fn types(ids: &[TypeId]) -> Vec<usize> {
    ids.iter().map(|t| t.index()).collect()
}

fn fields(items: &[FieldInit]) -> Vec<Value> {
    items.iter().map(|f| json!([f.name.as_str(), f.value.index(), span(f.span)])).collect()
}

fn declaration(item: &I) -> Value {
    match item {
        I::Signature { visibility, name, ty } => {
            json!(["Signature", visibility.rank(), name.as_str(), ty.index()])
        }
        I::Binding { visibility, name, params, body } => {
            json!(["Binding", visibility.rank(), name.as_str(), patterns(params), body.index()])
        }
        I::Foreign { visibility, symbol, name, ty } => {
            json!(["Foreign", visibility.rank(), symbol.as_str(), name.as_str(), ty.index()])
        }
        I::Type { visibility, opaque, name, params, def } => {
            let value = match def {
                TypeDef::Alias(t) => json!(["Alias", t.index()]),
                TypeDef::Union(variants) => json!([
                    "Union",
                    variants
                        .iter()
                        .map(|v| { json!([v.name.as_str(), types(&v.fields), span(v.span)]) })
                        .collect::<Vec<_>>()
                ]),
            };
            json!(["Type", visibility.rank(), opaque, name.as_str(), names(params), value])
        }
        I::Interface { visibility, name, params, methods } => json!([
            "Interface",
            visibility.rank(),
            name.as_str(),
            names(params),
            methods
                .iter()
                .map(|m| json!([m.name.as_str(), m.ty.index(), span(m.span)]))
                .collect::<Vec<_>>()
        ]),
        I::Module { name, body } => {
            json!(["Module", name.as_str(), body.iter().map(|v| v.index()).collect::<Vec<_>>()])
        }
        I::Example { body } => json!(["Example", body.index()]),
        I::Forall { binders, body } => json!(["Forall", patterns(binders), body.index()]),
        I::Error => json!(["Error"]),
    }
}

fn expression(expr: &E) -> Value {
    match expr {
        E::Int(s) => json!(["Int", s.as_str()]),
        E::Float(s) => json!(["Float", s.as_str()]),
        E::String(s) => json!(["String", s.as_str()]),
        E::Char(s) => json!(["Char", s.as_str()]),
        E::Var(s) => json!(["Var", s.as_str()]),
        E::Unit => json!(["Unit"]),
        E::App { func, arg } => json!(["App", func.index(), arg.index()]),
        E::Infix { op, lhs, rhs } => json!(["Infix", op.index(), lhs.index(), rhs.index()]),
        E::Prefix { op, operand } => json!(["Prefix", op.index(), operand.index()]),
        E::If { cond, then_branch, else_branch } => {
            json!(["If", cond.index(), then_branch.index(), else_branch.index()])
        }
        E::Lambda { params, body } => json!(["Lambda", patterns(params), body.index()]),
        E::Match { scrutinee, arms } => json!([
            "Match",
            scrutinee.index(),
            arms.iter()
                .map(|a| json!([a.pat.index(), a.body.index(), span(a.span)]))
                .collect::<Vec<_>>()
        ]),
        E::Block { stmts, tail } => json!([
            "Block",
            stmts
                .iter()
                .map(|s| json!([s.pat.index(), patterns(&s.params), s.value.index(), span(s.span)]))
                .collect::<Vec<_>>(),
            tail.index()
        ]),
        E::Field { base, field } => json!(["Field", base.index(), field.as_str()]),
        E::Record(items) => json!(["Record", fields(items)]),
        E::RecordUpdate { base, fields: items } => {
            json!(["RecordUpdate", base.index(), fields(items)])
        }
        E::Instance { name, methods } => json!([
            "Instance",
            name.as_str(),
            methods
                .iter()
                .map(|m| json!([
                    m.name.as_str(),
                    patterns(&m.params),
                    m.body.index(),
                    span(m.span)
                ]))
                .collect::<Vec<_>>()
        ]),
        E::Paren(id) => json!(["Paren", id.index()]),
        E::Tuple(ids) | E::List(ids) | E::Array(ids) => {
            let name = if matches!(expr, E::Tuple(_)) {
                "Tuple"
            } else if matches!(expr, E::List(_)) {
                "List"
            } else {
                "Array"
            };
            json!([name, ids.iter().map(|v| v.index()).collect::<Vec<_>>()])
        }
        E::Error => json!(["Error"]),
    }
}

fn pattern(pat: &P) -> Value {
    match pat {
        P::Var(s) => json!(["Var", s.as_str()]),
        P::Wildcard => json!(["Wildcard"]),
        P::Unit => json!(["Unit"]),
        P::Tuple(ids) => json!(["Tuple", patterns(ids)]),
        P::Paren(p) => json!(["Paren", p.index()]),
        P::Constructor { name, args } => json!(["Constructor", name.as_str(), patterns(args)]),
        P::Int(s) => json!(["Int", s.as_str()]),
        P::Float(s) => json!(["Float", s.as_str()]),
        P::String(s) => json!(["String", s.as_str()]),
        P::Char(s) => json!(["Char", s.as_str()]),
        P::Bool(b) => json!(["Bool", b]),
        P::List(ids) => json!(["List", patterns(ids)]),
        P::Cons { head, tail } => json!(["Cons", head.index(), tail.index()]),
        P::Or(ids) => json!(["Or", patterns(ids)]),
        P::As { pat, name } => json!(["As", pat.index(), name.as_str()]),
        P::Record { fields, open } => json!([
            "Record",
            open,
            fields
                .iter()
                .map(|f| json!([f.name.as_str(), f.pat.index(), f.punned, span(f.span)]))
                .collect::<Vec<_>>()
        ]),
        P::Error => json!(["Error"]),
    }
}

fn ty(kind: &T) -> Value {
    match kind {
        T::Var(s) => json!(["Var", s.as_str()]),
        T::Con(s) => json!(["Con", s.as_str()]),
        T::App { func, arg } => json!(["App", func.index(), arg.index()]),
        T::Arrow { from, to, effect } => json!([
            "Arrow",
            from.index(),
            to.index(),
            effect.as_ref().map(|e| json!([names(&e.labels), tail(e.tail), span(e.span)]))
        ]),
        T::Tuple(ids) => json!(["Tuple", types(ids)]),
        T::Record { fields, tail: row } => json!([
            "Record",
            tail(*row),
            fields
                .iter()
                .map(|f| json!([f.name.as_str(), f.ty.index(), span(f.span)]))
                .collect::<Vec<_>>()
        ]),
        T::EffectRow { labels, tail: row } => json!(["EffectRow", names(labels), tail(*row)]),
        T::Unit => json!(["Unit"]),
        T::Paren(id) => json!(["Paren", id.index()]),
        T::Error => json!(["Error"]),
    }
}

fn tree(module: &Module) -> Value {
    json!({
        "name": module.name.map(Symbol::as_str),
        "header": span(module.header),
        "imports": module.imports.iter().map(|d| json!([d.visibility.rank(), names(&d.path),
            d.path_spans.iter().copied().map(span).collect::<Vec<_>>(),
            d.alias.map(Symbol::as_str), d.alias_span.map(span), span(d.span)])).collect::<Vec<_>>(),
        "roots": module.roots.iter().map(|r| r.index()).collect::<Vec<_>>(),
        "items": module.items.iter().map(|i| (span(i.span), declaration(&i.kind))).collect::<Vec<_>>(),
        "expressions": module.exprs.iter().map(|e| (span(e.span), expression(&e.kind))).collect::<Vec<_>>(),
        "patterns": module.pats.iter().map(|p| (span(p.span), pattern(&p.kind))).collect::<Vec<_>>(),
        "types": module.types.iter().map(|t| (span(t.span), ty(&t.kind))).collect::<Vec<_>>(),
    })
}

pub(super) fn observe(text: &str) -> Value {
    let id = SourceId::new(0);
    let lexed = lex(id, text);
    let laid = layout(id, text, &lexed.tokens);
    let parsed = parse_module(id, text);
    let formatted = (!parsed.diagnostics.iter().any(|d| d.severity == Severity::Error))
        .then(|| fai_fmt::format(&parsed.module, &parsed.comments, text));
    json!({
        "tokens": tokens(&lexed.tokens),
        "comments": lexed.comments.iter().map(|c| (format!("{:?}", c.kind), span(c.range))).collect::<Vec<_>>(),
        "lexDiagnostics": diagnostics(&lexed.diagnostics),
        "layout": tokens(&laid.tokens),
        "layoutDiagnostics": diagnostics(&laid.diagnostics),
        "tree": tree(&parsed.module),
        "diagnostics": diagnostics(&parsed.diagnostics),
        "formatted": formatted,
    })
}
