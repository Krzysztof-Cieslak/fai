//! A portable, deterministic content fingerprint of a lowered definition.
//!
//! Unlike [`crate::pretty`] (a debugging aid), this rendering is **complete** and
//! **portable**: every [`ExprKind::Global`] is rendered through the caller's
//! namer (so a callee is identified by its module-qualified backend symbol, not a
//! process-local [`DefId`]), each referenced definition's arity is included, and
//! every node carries its canonical type. Hashing the result yields a key that
//! changes exactly when the emitted object could change, and is stable across
//! processes and runs (no interner ids, no file indices). The driver uses it as
//! the content key of the on-disk artifact cache.

use std::fmt::Write as _;

use fai_resolve::DefId;
use fai_types::render_canonical;

use crate::ir::{CExpr, ClosureAlloc, ExprKind, FieldIndex, FnAbi, Lit, LoweredDef, Prim, Repr};
use crate::niche::NicheKind;

/// Builds a portable, deterministic fingerprint string for `def`.
///
/// `namer` maps a definition to its backend symbol (module-qualified), `arity_of`
/// to its parameter count, and `abi_of` to its native calling-convention shape
/// (which parameters/result are passed as unboxed `Float`) — the same information
/// code generation emits into the object, so the fingerprint tracks exactly what
/// the object depends on. A definition's own ABI and each referenced callee's ABI
/// are keyed because they change how floats are marshalled at a call (raw bits vs
/// boxed) without necessarily changing any node's instantiated type. The ABI is
/// rendered only when non-uniform, so float-free code keeps its prior key.
#[must_use]
pub fn fingerprint_def(
    def: &LoweredDef,
    namer: &dyn Fn(DefId) -> String,
    arity_of: &dyn Fn(DefId) -> usize,
    abi_of: &dyn Fn(DefId) -> FnAbi,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "def {}/{}", namer(def.def), arity_of(def.def));
    // Borrowing changes the calling convention (the owned-ABI wrapper and which
    // arguments direct callers transfer), so it is part of the cache key.
    if def.borrows_any() {
        let _ = writeln!(out, "borrow {:?}", def.entry_borrowed);
    }
    // Reuse bodies are separate objects, but their presence exports this
    // object's lifted functions for imports from the specialized entry.
    if def.reuse_entry.is_some() {
        let _ = writeln!(out, "export-lambdas");
    }
    if def.entry_spread_params.iter().any(Option::is_some) {
        let _ = writeln!(out, "spread-params {:?}", def.entry_spread_params);
    }
    // The calling convention likewise changes the emitted code. The register ABI
    // (a direct-callable entry: `fn(env, a0, …) -> ret`) and the unboxed-slot
    // representation (raw `f64` for `Float`, untagged `i64` for `Int`) must all be
    // keyed, so a definition's own shape distinguishes it from a same-bodied one
    // with a different convention (e.g. a row-polymorphic entry, which keeps the
    // uniform array ABI, vs a non-row-polymorphic one; or a monomorphic-`Int`
    // callee vs a generic one instantiated at `Int`, which share a call-site type).
    let self_abi = abi_of(def.def);
    if self_abi.register_abi {
        let _ = writeln!(out, "regabi");
    }
    if !self_abi.is_uniform() {
        let _ = writeln!(out, "abi {}", abi_tag(&self_abi));
    }
    for (i, f) in def.fns.iter().enumerate() {
        if let Some(shapes) = def.data_shapes.get(i).filter(|shapes| !shapes.is_empty()) {
            let _ = writeln!(out, "data-shapes {shapes:?}");
        }
        let params: Vec<String> = f.params.iter().map(|p| format!("%{}", p.index())).collect();
        let caps: Vec<String> = f.captures.iter().map(|c| format!("%{}", c.index())).collect();
        let _ = write!(out, "fn{i}({})[{}] = ", params.join(","), caps.join(","));
        write_expr(&mut out, &f.body, namer, arity_of, abi_of);
        out.push('\n');
    }
    out
}

/// Renders a non-uniform [`FnAbi`] compactly (each parameter's representation and
/// the result's), for the cache key.
fn abi_tag(abi: &FnAbi) -> String {
    fn repr(r: &Repr) -> String {
        match r {
            Repr::Uniform => "u".to_owned(),
            Repr::ScalarFloat => "f".to_owned(),
            Repr::ScalarInt => "i".to_owned(),
            Repr::Niche(NicheKind::A) => "a".to_owned(),
            Repr::Niche(NicheKind::B) => "b".to_owned(),
            Repr::Spread(c) => format!("S{}>", c.iter().map(repr).collect::<String>()),
            Repr::TaggedResult(widths) => format!("R{},{}>", widths[0], widths[1]),
        }
    }
    let params: String = abi.params.iter().map(repr).collect();
    format!("p[{params}]r{}", repr(&abi.ret))
}

/// The niche-scheme suffix for a data node's fingerprint (empty for a standard
/// node), so a niche `Option`'s wrapper-free representation is part of the key.
fn niche_tag(niche: Option<NicheKind>) -> &'static str {
    match niche {
        None => "",
        Some(NicheKind::A) => "/na",
        Some(NicheKind::B) => "/nb",
    }
}

fn write_expr(
    out: &mut String,
    e: &CExpr,
    namer: &dyn Fn(DefId) -> String,
    arity_of: &dyn Fn(DefId) -> usize,
    abi_of: &dyn Fn(DefId) -> FnAbi,
) {
    match &e.kind {
        ExprKind::Lit(Lit::Int(n)) => {
            let _ = write!(out, "i{n}");
        }
        ExprKind::Lit(Lit::Float(bits)) => {
            let _ = write!(out, "f{bits}");
        }
        ExprKind::Lit(Lit::Char(c)) => {
            let _ = write!(out, "c{}", *c as u32);
        }
        ExprKind::Lit(Lit::Bool(b)) => {
            let _ = write!(out, "b{b}");
        }
        ExprKind::Lit(Lit::Str(bytes)) => {
            let _ = write!(out, "s{bytes:?}");
        }
        ExprKind::Lit(Lit::Unit) => out.push('u'),
        ExprKind::Local(id) => {
            let _ = write!(out, "%{}", id.index());
        }
        ExprKind::Global(def) => {
            // Module-qualified symbol + arity: exactly what codegen emits for a
            // call, so the key is stable across processes (no DefId/SourceId). The
            // callee's ABI (rendered only when non-uniform) decides whether a
            // direct call marshals a parameter/result as raw `f64` bits or an
            // untagged `i64`, independently of this reference's instantiated type,
            // so it is part of the key too.
            let _ = write!(out, "@{}/{}", namer(*def), arity_of(*def));
            let abi = abi_of(*def);
            if abi.register_abi {
                out.push_str("/reg");
            }
            if !abi.is_uniform() {
                let _ = write!(out, "/{}", abi_tag(&abi));
            }
        }
        ExprKind::Prim { op, args } => {
            let _ = write!(out, "(p:{}", prim_tag(*op));
            for a in args {
                out.push(' ');
                write_expr(out, a, namer, arity_of, abi_of);
            }
            out.push(')');
        }
        ExprKind::Foreign { symbol, args, marshalled } => {
            // The native symbol decides which runtime function the out-of-line call
            // links to, and `marshalled` decides the call's ABI (raw value vs
            // converted scalars/strings) — both change the emitted code, so both are
            // part of the key (the interned id is process-local — hash its string).
            let m = if *marshalled { "m" } else { "r" };
            let _ = write!(out, "(fgn{m}:{}", symbol.as_str());
            for a in args {
                out.push(' ');
                write_expr(out, a, namer, arity_of, abi_of);
            }
            out.push(')');
        }
        ExprKind::App { func, args, reuse, alloc } => {
            out.push_str("(app ");
            // A stack-allocated partial application selects a distinct cell, so the
            // allocation kind is part of the cache key (only `Stack` differs from
            // the default; emitted compactly to avoid churn on the common call).
            if matches!(alloc, ClosureAlloc::Stack) {
                out.push_str("stack ");
            }
            write_expr(out, func, namer, arity_of, abi_of);
            for a in args {
                out.push(' ');
                write_expr(out, a, namer, arity_of, abi_of);
            }
            // Forwarded reuse tokens select the callee's token-taking entry and the
            // per-slot marshalling (slot count and which slots are padded), so they
            // are part of the cache key.
            if !reuse.is_empty() {
                let toks: Vec<String> = reuse
                    .iter()
                    .map(|t| t.map_or_else(|| "_".to_owned(), |l| format!("%{}", l.index())))
                    .collect();
                let _ = write!(out, " @[{}]", toks.join(","));
            }
            out.push(')');
        }
        ExprKind::If { cond, then, els } => {
            out.push_str("(if ");
            write_expr(out, cond, namer, arity_of, abi_of);
            out.push(' ');
            write_expr(out, then, namer, arity_of, abi_of);
            out.push(' ');
            write_expr(out, els, namer, arity_of, abi_of);
            out.push(')');
        }
        ExprKind::Let { local, value, body } => {
            let _ = write!(out, "(let %{} ", local.index());
            write_expr(out, value, namer, arity_of, abi_of);
            out.push(' ');
            write_expr(out, body, namer, arity_of, abi_of);
            out.push(')');
        }
        ExprKind::MakeClosure { func, captures, alloc } => {
            // The allocation kind selects the cell representation (static / stack /
            // heap), so it is part of the cache key.
            let caps: Vec<String> = captures.iter().map(|c| format!("%{}", c.index())).collect();
            let a = match alloc {
                ClosureAlloc::Static => 's',
                ClosureAlloc::Stack => 'k',
                ClosureAlloc::Heap => 'h',
            };
            let _ = write!(out, "(clo{a} fn{} [{}])", func.index(), caps.join(","));
        }
        ExprKind::MakeData { tag, args, reuse, scalars, niche } => {
            // The scalar bitmap selects the descriptor and box/raw field handling,
            // and the niche scheme selects the wrapper-free representation, so both
            // are part of the cache key.
            let n = niche_tag(*niche);
            match reuse {
                Some(t) => {
                    let _ = write!(out, "(data@%{} {tag}/s{scalars}{n}", t.index());
                }
                None => {
                    let _ = write!(out, "(data {tag}/s{scalars}{n}");
                }
            }
            for a in args {
                out.push(' ');
                write_expr(out, a, namer, arity_of, abi_of);
            }
            out.push(')');
        }
        ExprKind::DataTag { base, niche } => {
            let _ = write!(out, "(tag{} ", niche_tag(*niche));
            write_expr(out, base, namer, arity_of, abi_of);
            out.push(')');
        }
        ExprKind::DataField { base, index, scalar, niche } => {
            let s = if *scalar { "f" } else { "" };
            let nq = niche_tag(*niche);
            match index {
                FieldIndex::Const(n) => {
                    let _ = write!(out, "(field{s}{nq} {n} ");
                }
                FieldIndex::Dyn { base: off, evidence } => {
                    let _ = write!(out, "(field{s}{nq} {off}+%{} ", evidence.index());
                }
            }
            write_expr(out, base, namer, arity_of, abi_of);
            out.push(')');
        }
        ExprKind::Spread { components } => {
            out.push_str("(spread");
            for c in components {
                out.push(' ');
                write_expr(out, c, namer, arity_of, abi_of);
            }
            out.push(')');
        }
        ExprKind::LetMany { locals, value, body } => {
            let ls: Vec<String> = locals.iter().map(|l| format!("%{}", l.index())).collect();
            let _ = write!(out, "(letmany [{}] ", ls.join(","));
            write_expr(out, value, namer, arity_of, abi_of);
            out.push(' ');
            write_expr(out, body, namer, arity_of, abi_of);
            out.push(')');
        }
        ExprKind::Reset { value, token, body } => {
            let _ = write!(out, "(reset %{} ", token.index());
            write_expr(out, value, namer, arity_of, abi_of);
            out.push(' ');
            write_expr(out, body, namer, arity_of, abi_of);
            out.push(')');
        }
        ExprKind::FreeReuse { token, body } => {
            let _ = write!(out, "(free-reuse %{} ", token.index());
            write_expr(out, body, namer, arity_of, abi_of);
            out.push(')');
        }
        ExprKind::Dup { local, body } => {
            let _ = write!(out, "(dup %{} ", local.index());
            write_expr(out, body, namer, arity_of, abi_of);
            out.push(')');
        }
        ExprKind::Drop { local, body } => {
            let _ = write!(out, "(drop %{} ", local.index());
            write_expr(out, body, namer, arity_of, abi_of);
            out.push(')');
        }
        ExprKind::Join { params, body } => {
            let ps: Vec<String> = params.iter().map(|p| format!("%{}", p.index())).collect();
            let _ = write!(out, "(join [{}] ", ps.join(","));
            write_expr(out, body, namer, arity_of, abi_of);
            out.push(')');
        }
        ExprKind::Recur { args } => {
            out.push_str("(recur");
            for a in args {
                out.push(' ');
                write_expr(out, a, namer, arity_of, abi_of);
            }
            out.push(')');
        }
        ExprKind::HoleStart { hole, body } => {
            let _ = write!(out, "(holestart %{} ", hole.index());
            write_expr(out, body, namer, arity_of, abi_of);
            out.push(')');
        }
        ExprKind::HoleFill { hole, cell, field } => {
            let _ = write!(out, "(holefill %{} {field} ", hole.index());
            write_expr(out, cell, namer, arity_of, abi_of);
            out.push(')');
        }
        ExprKind::HoleClose { hole, base } => {
            let _ = write!(out, "(holeclose %{} ", hole.index());
            write_expr(out, base, namer, arity_of, abi_of);
            out.push(')');
        }
        ExprKind::Error => out.push_str("<err>"),
    }
    // Each node carries its canonical type. Code generation derives both layout
    // (record field offsets) and the inlined reference-count shape (a value's
    // dup/drop strategy) from types, so the type is part of the cache key.
    let _ = write!(out, ":{}", render_canonical(&e.ty));
}

/// A stable semantic tag. Internal operations sharing a runtime fallback still
/// need distinct keys when their native fast paths have different preconditions.
fn prim_tag(op: Prim) -> &'static str {
    match op {
        Prim::ArrayPushReserved => "fai_array_push_reserved",
        _ => op.runtime_symbol(),
    }
}

#[cfg(test)]
mod tests {
    use fai_db::{Db, FaiDatabase};
    use fai_resolve::module_name;
    use fai_syntax::Symbol;

    use super::*;
    use crate::core;

    #[test]
    fn reserved_array_push_has_a_distinct_native_cache_key() {
        let mut db = FaiDatabase::new();
        let id = db.add_source("M.fai".into(), "module M\nlet append xs value = xs\n".into());
        let mut definition =
            (*core(&db, db.source_file(id).unwrap(), Symbol::intern("append"))).clone();
        let params = &definition.entry().params;
        definition.fns[0].body = CExpr::new(
            ExprKind::Prim {
                op: Prim::ArrayPush,
                args: vec![
                    CExpr::new(
                        ExprKind::Local(params[0]),
                        fai_types::Ty::array(fai_types::Ty::int()),
                    ),
                    CExpr::new(ExprKind::Local(params[1]), fai_types::Ty::int()),
                ],
            },
            fai_types::Ty::array(fai_types::Ty::int()),
        );
        let key = |definition: &LoweredDef| {
            fingerprint_def(definition, &|_| "M.append".into(), &|_| 2, &|_| FnAbi::default())
        };
        let ordinary = key(&definition);
        let ExprKind::Prim { op, .. } = &mut definition.fns[0].body.kind else { unreachable!() };
        *op = Prim::ArrayPushReserved;
        assert_ne!(ordinary, key(&definition));
    }

    /// A namer mirroring the backend's `symbol_base`, so the fingerprint test is
    /// self-contained.
    fn namer(db: &FaiDatabase, def: DefId) -> String {
        let label = db
            .source_file(def.file)
            .and_then(|f| module_name(db, f))
            .map_or_else(|| "M".to_owned(), |m| m.0.as_str().to_owned());
        let sanitized: String =
            label.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        format!("fai_{sanitized}_{}", def.name)
    }

    fn fingerprint(src: &str, name: &str) -> String {
        let mut db = FaiDatabase::new();
        fai_types::std_lib::load_std(&mut db);
        let id = db.add_source("M.fai".into(), src.to_owned());
        let file = db.source_file(id).unwrap();
        let lowered = core(&db, file, Symbol::intern(name));
        let key = fingerprint_def(&lowered, &|d| namer(&db, d), &|_| 0, &|_| FnAbi::default());
        fai_test_cases::value("objectKey", src, name, key)
    }

    #[test]
    fn distinguishes_different_bodies() {
        let a = fingerprint("module M\n\nlet f x = x + 1\n", "f");
        let b = fingerprint("module M\n\nlet f x = x + 2\n", "f");
        assert_ne!(a, b);
    }

    #[test]
    fn distinguishes_foreign_symbols() {
        // Two foreign declarations differing only in their native symbol must
        // produce different cache keys, or a stale object could be reused across
        // them.
        let a = fingerprint("module M\n\nforeign \"fai_a\" w : Int -> Int / { Console }\n", "w");
        let b = fingerprint("module M\n\nforeign \"fai_b\" w : Int -> Int / { Console }\n", "w");
        assert_ne!(a, b);
    }

    #[test]
    fn distinguishes_literal_kinds() {
        let int = fingerprint("module M\n\nlet f x = 1\n", "f");
        let string = fingerprint("module M\n\nlet f x = \"1\"\n", "f");
        let boolean = fingerprint("module M\n\nlet f x = true\n", "f");
        assert_ne!(int, string);
        assert_ne!(int, boolean);
        assert_ne!(string, boolean);
    }

    #[test]
    fn char_literal_is_distinct_from_other_literals() {
        // A char must hash differently from every other literal kind — in
        // particular from an `Int` of the same code point (`'a'` vs `97`), or a
        // stale cached object could be reused across a Char/Int edit.
        let chr = fingerprint("module M\n\nlet f x = 'a'\n", "f");
        let int = fingerprint("module M\n\nlet f x = 97\n", "f");
        let other_chr = fingerprint("module M\n\nlet f x = 'b'\n", "f");
        let string = fingerprint("module M\n\nlet f x = \"a\"\n", "f");
        assert_ne!(chr, int);
        assert_ne!(chr, other_chr);
        assert_ne!(chr, string);
    }

    #[test]
    fn stable_for_identical_bodies_across_databases() {
        // Two independent databases (fresh interners, fresh file ids) must yield
        // identical fingerprints — nothing process-local leaks into the key.
        let a = fingerprint("module M\n\nlet f x = x + 1\n", "f");
        let b = fingerprint("module M\n\nlet f x = x + 1\n", "f");
        assert_eq!(a, b);
    }

    #[test]
    fn type_distinguishes_structurally_identical_defs() {
        // Same name and structure (`f x = x`), different types: the annotated
        // `Int -> Int` and the inferred `'a -> 'a` must hash differently, because
        // every node carries its canonical type.
        let inferred = fingerprint("module M\n\nlet f x = x\n", "f");
        let annotated = fingerprint("module M\n\npublic f : Int -> Int\nlet f x = x\n", "f");
        assert_ne!(inferred, annotated);
    }

    /// Lowers a def that references another (so its body holds a `Global`).
    fn caller() -> (FaiDatabase, LoweredDef) {
        let mut db = FaiDatabase::new();
        fai_types::std_lib::load_std(&mut db);
        let id = db.add_source(
            "M.fai".into(),
            "module M\n\nlet helper x = x + 1\n\nlet g x = helper x\n".into(),
        );
        let file = db.source_file(id).unwrap();
        let lowered = (*core(&db, file, Symbol::intern("g"))).clone();
        (db, lowered)
    }

    #[test]
    fn module_naming_is_part_of_the_key() {
        // The same lowered def fingerprinted under two different module namings
        // differs, because every `Global` (and the def id) is rendered via the
        // namer — this is what `pretty_def` drops and the fingerprint must not.
        let (_db, g) = caller();
        let under_a =
            fingerprint_def(&g, &|d| format!("fai_A_{}", d.name), &|_| 1, &|_| FnAbi::default());
        let under_b =
            fingerprint_def(&g, &|d| format!("fai_B_{}", d.name), &|_| 1, &|_| FnAbi::default());
        assert_ne!(under_a, under_b);
    }

    #[test]
    fn callee_arity_is_part_of_the_key() {
        // A reference's arity decides whether codegen forces a value or passes a
        // closure, so it must be in the key.
        let (_db, g) = caller();
        let namer = |d: DefId| format!("fai_M_{}", d.name);
        let arity_one = fingerprint_def(&g, &namer, &|_| 1, &|_| FnAbi::default());
        let arity_two = fingerprint_def(&g, &namer, &|_| 2, &|_| FnAbi::default());
        assert_ne!(arity_one, arity_two);
    }

    #[test]
    fn definition_float_abi_is_part_of_the_key() {
        // A definition's own unboxed-float calling convention changes its emitted
        // code (raw-bits parameters/result and the bridging wrapper), so it must
        // be keyed even when the body and types are identical.
        let (_db, g) = caller();
        let namer = |d: DefId| format!("fai_M_{}", d.name);
        let uniform = fingerprint_def(&g, &namer, &|_| 1, &|_| FnAbi::default());
        let float = fingerprint_def(&g, &namer, &|_| 1, &|_| FnAbi {
            params: vec![Repr::ScalarFloat],
            ret: Repr::ScalarFloat,
            register_abi: true,
        });
        assert_ne!(uniform, float);
    }

    #[test]
    fn definition_int_abi_is_part_of_the_key() {
        // A definition's own untagged-`Int` calling convention changes its emitted
        // code (raw `i64` parameters/result, the bridging wrapper, and bare inline
        // arithmetic), so it must be keyed even when the body and types match a
        // generic (tagged) version with the same register transport.
        let (_db, g) = caller();
        let namer = |d: DefId| format!("fai_M_{}", d.name);
        let tagged = fingerprint_def(&g, &namer, &|_| 1, &|_| FnAbi::register_uniform(1));
        let raw = fingerprint_def(&g, &namer, &|_| 1, &|_| FnAbi {
            params: vec![Repr::ScalarInt],
            ret: Repr::ScalarInt,
            register_abi: true,
        });
        assert_ne!(tagged, raw);
    }

    #[test]
    fn definition_register_abi_is_part_of_the_key() {
        // The register-passing calling convention changes the emitted entry and its
        // direct callers, so it must be keyed even when the float ABI is uniform
        // (the case a same-bodied row-polymorphic vs non-row-polymorphic pair hits:
        // identical float shape, different transport).
        let (_db, g) = caller();
        let namer = |d: DefId| format!("fai_M_{}", d.name);
        let uniform = fingerprint_def(&g, &namer, &|_| 1, &|_| FnAbi::default());
        let register = fingerprint_def(&g, &namer, &|_| 1, &|_| FnAbi::register_uniform(1));
        assert_ne!(uniform, register);
    }

    #[test]
    fn callee_float_abi_is_part_of_the_key() {
        // A callee that is monomorphic `Float` (raw-bits ABI) vs generic
        // (boxed/uniform) flips the caller's marshalling even when the
        // instantiated call-site type is identical, so the callee's ABI is keyed.
        let (_db, g) = caller(); // `g` calls `helper`
        let namer = |d: DefId| format!("fai_M_{}", d.name);
        let helper_uniform = fingerprint_def(&g, &namer, &|_| 1, &|d: DefId| {
            if d.name.as_str() == "helper" {
                FnAbi {
                    params: vec![Repr::ScalarFloat],
                    ret: Repr::ScalarFloat,
                    register_abi: true,
                }
            } else {
                FnAbi::default()
            }
        });
        let all_uniform = fingerprint_def(&g, &namer, &|_| 1, &|_| FnAbi::default());
        assert_ne!(helper_uniform, all_uniform);
    }

    #[test]
    fn callee_int_abi_is_part_of_the_key() {
        // A callee that is monomorphic `Int` (untagged raw `i64` ABI) vs generic
        // (tagged/uniform) flips the caller's marshalling even when the
        // instantiated call-site type is identical, so the callee's ABI is keyed.
        let (_db, g) = caller(); // `g` calls `helper`
        let namer = |d: DefId| format!("fai_M_{}", d.name);
        let helper_raw = fingerprint_def(&g, &namer, &|_| 1, &|d: DefId| {
            if d.name.as_str() == "helper" {
                FnAbi { params: vec![Repr::ScalarInt], ret: Repr::ScalarInt, register_abi: true }
            } else {
                FnAbi::register_uniform(1)
            }
        });
        let all_tagged = fingerprint_def(&g, &namer, &|_| 1, &|_| FnAbi::register_uniform(1));
        assert_ne!(helper_raw, all_tagged);
    }

    #[test]
    fn callee_register_transport_is_part_of_the_key() {
        let (_db, g) = caller();
        let namer = |d: DefId| d.name.as_str().to_owned();
        let uniform = fingerprint_def(&g, &namer, &|_| 1, &|_| FnAbi::default());
        let register = fingerprint_def(&g, &namer, &|_| 1, &|d| {
            if d.name.as_str() == "helper" { FnAbi::register_uniform(1) } else { FnAbi::default() }
        });
        assert_ne!(uniform, register);
    }

    #[test]
    fn reuse_presence_keys_linkage_but_not_the_specialized_body() {
        let (_db, mut g) = caller();
        let fingerprint = |g: &LoweredDef| {
            fingerprint_def(g, &|d| d.name.as_str().into(), &|_| 1, &|_| FnAbi::default())
        };
        let before = fingerprint(&g);
        g.reuse_entry = Some(g.entry().clone());
        let exported = fingerprint(&g);
        assert_ne!(before, exported);
        g.reuse_entry.as_mut().unwrap().body =
            CExpr::new(ExprKind::Lit(Lit::Int(9)), fai_types::Ty::int());
        assert_eq!(exported, fingerprint(&g));
    }

    #[test]
    fn spread_component_mapping_is_part_of_the_key() {
        let (_db, mut g) = caller();
        let fingerprint = |g: &LoweredDef| {
            fingerprint_def(g, &|d| d.name.as_str().into(), &|_| 1, &|_| FnAbi::default())
        };
        let a = fai_resolve::LocalId::from_index(1);
        let b = fai_resolve::LocalId::from_index(2);
        g.entry_spread_params = vec![Some(vec![a, b])];
        let original = fingerprint(&g);
        g.entry_spread_params = vec![Some(vec![b, a])];
        assert_ne!(original, fingerprint(&g));
    }
}
