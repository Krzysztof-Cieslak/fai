//! An abstract reference-count interpreter that checks soundness of a
//! reference-counted definition.
//!
//! [`check_rc`] walks each function on every path, modeling ownership
//! (owned-live / consumed / dropped), borrowing (projection bases and offset
//! evidence read without consuming), captures (borrowed, never dropped), and the
//! reuse token threaded by `Reset`/`MakeData`. It verifies that every owned
//! binding is consumed-or-dropped exactly once per path, that no value is used
//! after release or dropped twice, that captures are never dropped, and that the
//! two arms of an `if` leave a consistent reference state. It returns the first
//! violation it finds as a human-readable message rather than panicking, so it is
//! usable both as a test oracle here and over generated/end-to-end programs.

use std::collections::HashMap;

use fai_core::ir::{CExpr, CoreFn, ExprKind, FieldIndex, LoweredDef};
use fai_resolve::{DefId, LocalId};

/// A spread anchor has no runtime owner. Used components follow the usual
/// linear discipline; unused scalar registers need no entry drop. Keep the
/// anchor unbound so an accidental read of it remains a verification error.
fn bind_spread(
    def: &LoweredDef,
    function: &CoreFn,
    refs: &mut HashMap<LocalId, i64>,
) -> Result<(), String> {
    if def.entry_spread_params.is_empty() {
        return Ok(());
    }
    let used = crate::fv_owned(&function.body, &crate::Locals::default());
    let mut bound: crate::Locals =
        function.params.iter().chain(&function.captures).copied().collect();
    for &component in def.entry_spread_params.iter().flatten().flatten() {
        if !bound.insert(component) {
            return Err(format!("rebound spread component %{}", component.index()));
        }
        if used.contains(&component) {
            refs.insert(component, 1);
        }
    }
    Ok(())
}

/// Verifies the reference-count soundness invariants on every function of `def`.
///
/// `arg_borrows(callee, nargs)` reports the callee's per-argument borrow flags for
/// a saturated direct call, mirroring what reference counting used to decide
/// whether each argument is consumed (owned) or merely lent (borrowed).
///
/// Returns `Ok(())` when sound, or `Err(message)` describing the first violation.
pub fn check_rc(
    def: &LoweredDef,
    arg_borrows: &dyn Fn(DefId, usize) -> Vec<bool>,
) -> Result<(), String> {
    let spread = |pos| def.entry_spread_params.get(pos).is_some_and(Option::is_some);
    for (i, f) in def.fns.iter().enumerate() {
        // Borrowed slots (captures, and the entry's borrowed parameters) are read
        // but never owned/dropped by this function.
        let mut captures: std::collections::HashSet<LocalId> = f.captures.iter().copied().collect();
        let mut refs: HashMap<LocalId, i64> = HashMap::new();
        if i == 0 {
            bind_spread(def, f, &mut refs)?;
        }
        for (pos, &p) in f.params.iter().enumerate() {
            if i == 0 && spread(pos) {
                continue;
            }
            if i == 0 && def.entry_param_borrowed(pos) {
                captures.insert(p); // borrowed: lent by the caller, not owned here
            } else {
                refs.insert(p, 1);
            }
        }
        let mut ck = Checker {
            captures: &captures,
            fn_index: i,
            arg_borrows,
            projections: HashMap::new(),
            loop_borrowed: None,
        };
        ck.eval(&f.body, &mut refs)?;
        for (l, n) in &refs {
            if *n != 0 {
                return Err(format!("fn{i}: local %{} left with {n} refs at exit", l.index()));
            }
        }
    }
    // The token-taking specialized entry, when present: its leading parameters are
    // the reuse tokens (linear, like reset tokens — consumed exactly once per path
    // by a construction, a forwarding call, or a free), followed by the same source
    // parameters as the entry (which carry its borrow signature).
    if let Some(re) = &def.reuse_entry {
        let source = def.fns[0].params.len();
        let tokens = re.params.len().saturating_sub(source);
        let mut captures: std::collections::HashSet<LocalId> =
            re.captures.iter().copied().collect();
        let mut refs: HashMap<LocalId, i64> = HashMap::new();
        bind_spread(def, re, &mut refs)?;
        for (pos, &p) in re.params.iter().enumerate() {
            // The source parameters begin after the leading token parameters and
            // carry the entry's borrow flags.
            if pos >= tokens && spread(pos - tokens) {
                continue;
            }
            if pos >= tokens && def.entry_param_borrowed(pos - tokens) {
                captures.insert(p);
            } else {
                refs.insert(p, 1);
            }
        }
        let mut ck = Checker {
            captures: &captures,
            fn_index: usize::MAX,
            arg_borrows,
            projections: HashMap::new(),
            loop_borrowed: None,
        };
        ck.eval(&re.body, &mut refs)?;
        for (l, n) in &refs {
            if *n != 0 {
                return Err(format!(
                    "reuse entry: local %{} left with {n} refs at exit",
                    l.index()
                ));
            }
        }
    }
    Ok(())
}

struct Checker<'a> {
    captures: &'a std::collections::HashSet<LocalId>,
    fn_index: usize,
    arg_borrows: &'a dyn Fn(DefId, usize) -> Vec<bool>,
    /// Borrowed slots remain valid only while their ultimate owner is live.
    /// Their `refs` entry counts extra owners acquired by explicit duplicates.
    projections: HashMap<LocalId, LocalId>,
    /// Borrowing modes of the innermost loop's carried parameters.
    loop_borrowed: Option<Vec<bool>>,
}

impl Checker<'_> {
    fn owned(&self, x: LocalId) -> bool {
        !self.captures.contains(&x)
    }

    /// Consumes one owned reference of `x` (no-op for a borrowed capture).
    /// A borrowed slot must first acquire an extra owner with `Dup`.
    fn consume(&self, x: LocalId, refs: &mut HashMap<LocalId, i64>) -> Result<(), String> {
        if self.projections.contains_key(&x) {
            let count = refs.get_mut(&x).expect("borrowed slot has an acquired-reference count");
            if *count == 0 {
                return Err(format!(
                    "fn{}: consumption of borrowed slot %{}",
                    self.fn_index,
                    x.index()
                ));
            }
            *count -= 1;
            return Ok(());
        }
        if !self.owned(x) {
            return Ok(());
        }
        let Some(n) = refs.get_mut(&x) else {
            return Err(format!("fn{}: consume of unbound/owned %{}", self.fn_index, x.index()));
        };
        if *n < 1 {
            return Err(format!("fn{}: use of released %{}", self.fn_index, x.index()));
        }
        *n -= 1;
        Ok(())
    }

    /// Loans must still have an owner after *all* argument transfers.
    fn operands(
        &mut self,
        args: &[CExpr],
        borrows: &[bool],
        refs: &mut HashMap<LocalId, i64>,
    ) -> Result<(), String> {
        for (i, arg) in args.iter().enumerate() {
            if !borrows.get(i).copied().unwrap_or(false) {
                self.eval(arg, refs)?;
            }
        }
        for (arg, &borrow) in args.iter().zip(borrows) {
            if borrow {
                match arg.kind {
                    ExprKind::Local(x) => self.borrow(x, refs)?,
                    // Field borrowing can introduce immediate slot offsets
                    // after ownership insertion.
                    ExprKind::Lit(_) => {}
                    _ => {
                        return Err(format!(
                            "fn{}: borrowed argument has no local owner",
                            self.fn_index
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Reads `x` without consuming it (borrow); the value must still be alive.
    fn borrow(&self, x: LocalId, refs: &HashMap<LocalId, i64>) -> Result<(), String> {
        if let Some(&parent) = self.projections.get(&x) {
            if refs.get(&x).is_some_and(|count| *count > 0) {
                return Ok(());
            }
            return self.borrow(parent, refs);
        }
        if !self.owned(x) {
            return Ok(());
        }
        let n = refs.get(&x).copied().unwrap_or(0);
        if n < 1 {
            return Err(format!("fn{}: borrow of released/unbound %{}", self.fn_index, x.index()));
        }
        Ok(())
    }

    fn eval(&mut self, e: &CExpr, refs: &mut HashMap<LocalId, i64>) -> Result<(), String> {
        match &e.kind {
            ExprKind::Lit(_) | ExprKind::Global(_) | ExprKind::Error => {}
            ExprKind::Local(x) => self.consume(*x, refs)?,
            ExprKind::Prim { op, args } => {
                let borrows = crate::prim_borrows(*op, args);
                self.operands(args, &borrows, refs)?;
            }
            // A foreign call consumes every operand (no borrowing variants).
            ExprKind::Foreign { args, .. } => {
                for a in args {
                    self.eval(a, refs)?;
                }
            }
            ExprKind::MakeData { args, reuse, .. } => {
                for a in args {
                    self.eval(a, refs)?;
                }
                if let Some(t) = reuse {
                    self.consume(*t, refs)?; // the reuse token is consumed here
                }
            }
            ExprKind::App { func, args, reuse, .. } => {
                self.eval(func, refs)?;
                let borrows = match &func.kind {
                    ExprKind::Global(def) => (self.arg_borrows)(*def, args.len()),
                    _ => Vec::new(),
                };
                self.operands(args, &borrows, refs)?;
                // Each forwarded reuse token is consumed by the call (the callee
                // reuses or frees it), exactly like a `MakeData` reuse token; a
                // null-token pad (`None`) is no value, so it is skipped.
                for t in reuse.iter().flatten() {
                    self.consume(*t, refs)?;
                }
            }
            ExprKind::MakeClosure { captures, .. } => {
                for &c in captures {
                    self.consume(c, refs)?;
                }
            }
            ExprKind::DataTag { base, .. } => self.borrow_atom(base, refs)?,
            ExprKind::DataField { base, index, .. } => {
                self.borrow_atom(base, refs)?;
                if let FieldIndex::Dyn { evidence, .. } = index {
                    self.borrow(*evidence, refs)?;
                }
            }
            ExprKind::If { cond, then, els } => {
                // The condition (an immediate Bool) is consumed by the test.
                self.eval(cond, refs)?;
                let mut t = refs.clone();
                let mut e2 = refs.clone();
                self.eval(then, &mut t)?;
                self.eval(els, &mut e2)?;
                if t != e2 {
                    return Err(format!(
                        "fn{}: branches leave inconsistent reference state",
                        self.fn_index
                    ));
                }
                *refs = t;
            }
            ExprKind::Let { local, value, body } => {
                self.eval(value, refs)?;
                if let ExprKind::Prim {
                    op: fai_core::Prim::ArrayPeek | fai_core::Prim::DataPeek,
                    args,
                } = &value.kind
                    && let Some(ExprKind::Local(parent)) = args.first().map(|a| &a.kind)
                {
                    if self.projections.insert(*local, *parent).is_some()
                        || refs.contains_key(local)
                    {
                        return Err(format!(
                            "fn{}: rebound borrowed slot %{}",
                            self.fn_index,
                            local.index()
                        ));
                    }
                    refs.insert(*local, 0);
                    self.eval(body, refs)?;
                    self.projections.remove(local);
                    let remaining = refs.remove(local).unwrap_or(0);
                    if remaining != 0 {
                        return Err(format!(
                            "fn{}: borrowed slot %{} left with {remaining} acquired refs",
                            self.fn_index,
                            local.index()
                        ));
                    }
                    return Ok(());
                }
                if refs.insert(*local, 1).is_some() {
                    return Err(format!("fn{}: rebound %{}", self.fn_index, local.index()));
                }
                self.eval(body, refs)?;
                let n = refs.remove(local).unwrap_or(0);
                if n != 0 {
                    return Err(format!(
                        "fn{}: let %{} left with {n} refs",
                        self.fn_index,
                        local.index()
                    ));
                }
            }
            ExprKind::Dup { local, body } => {
                if self.projections.contains_key(local) {
                    self.borrow(*local, refs)?;
                    *refs.get_mut(local).expect("borrowed slot counter") += 1;
                } else if self.owned(*local) {
                    let Some(n) = refs.get_mut(local) else {
                        return Err(format!(
                            "fn{}: dup of unbound %{}",
                            self.fn_index,
                            local.index()
                        ));
                    };
                    if *n < 1 {
                        return Err(format!(
                            "fn{}: dup of released %{}",
                            self.fn_index,
                            local.index()
                        ));
                    }
                    *n += 1;
                }
                self.eval(body, refs)?;
            }
            ExprKind::Drop { local, body } => {
                if !self.owned(*local) {
                    return Err(format!(
                        "fn{}: drop of captured %{}",
                        self.fn_index,
                        local.index()
                    ));
                }
                self.consume(*local, refs)?;
                self.eval(body, refs)?;
            }
            ExprKind::Reset { value, token, body } => {
                self.eval(value, refs)?;
                if refs.insert(*token, 1).is_some() {
                    return Err(format!(
                        "fn{}: rebound reuse token %{}",
                        self.fn_index,
                        token.index()
                    ));
                }
                self.eval(body, refs)?;
                let n = refs.remove(token).unwrap_or(0);
                if n != 0 {
                    return Err(format!(
                        "fn{}: reuse token %{} left with {n} refs",
                        self.fn_index,
                        token.index()
                    ));
                }
            }
            // A spread's components are consumed into the multi-value result/argument
            // (scalar floats: their dup/drop are runtime no-ops, but the linear
            // discipline still balances).
            ExprKind::Spread { components } => {
                for a in components {
                    self.eval(a, refs)?;
                }
            }
            // Binds the result components of a multi-result call (like a `Let`, with
            // several freshly owned bound locals).
            ExprKind::LetMany { locals, value, body } => {
                self.eval(value, refs)?;
                for l in locals {
                    if refs.insert(*l, 1).is_some() {
                        return Err(format!("fn{}: rebound %{}", self.fn_index, l.index()));
                    }
                }
                self.eval(body, refs)?;
                for l in locals {
                    let n = refs.remove(l).unwrap_or(0);
                    if n != 0 {
                        return Err(format!(
                            "fn{}: letmany %{} left with {n} refs",
                            self.fn_index,
                            l.index()
                        ));
                    }
                }
            }
            // Freeing a token consumes its one reference (like a `MakeData` that
            // reuses it would), so a path that frees and a path that reuses leave a
            // consistent state.
            ExprKind::FreeReuse { token, body } => {
                self.consume(*token, refs)?;
                self.eval(body, refs)?;
            }
            // The loop's carried locals are already bound (function parameters and,
            // for a destination-passing loop, the hole). Each `Recur`/`HoleClose`
            // along a path consumes them, so loop balance falls out of the existing
            // per-path consistency check; the body is evaluated once here.
            ExprKind::Join { params, body } => {
                let saved = self.loop_borrowed.take();
                self.loop_borrowed =
                    Some(params.iter().map(|param| self.captures.contains(param)).collect());
                self.eval(body, refs)?;
                self.loop_borrowed = saved;
            }
            // A tail back-edge consumes the new loop-carried values (the next
            // iteration's parameters). It is terminal.
            ExprKind::Recur { args } => {
                for (index, a) in args.iter().enumerate() {
                    if self
                        .loop_borrowed
                        .as_ref()
                        .is_some_and(|borrowed| borrowed.get(index) == Some(&true))
                    {
                        self.borrow_atom(a, refs)?;
                    } else {
                        self.eval(a, refs)?;
                    }
                }
            }
            // The hole is a linear token: born here (like a reuse token), advanced
            // by `HoleFill`, consumed by `HoleClose` — exactly once per path.
            ExprKind::HoleStart { hole, body } => {
                if refs.insert(*hole, 1).is_some() {
                    return Err(format!(
                        "fn{}: rebound hole token %{}",
                        self.fn_index,
                        hole.index()
                    ));
                }
                self.eval(body, refs)?;
                let n = refs.remove(hole).unwrap_or(0);
                if n != 0 {
                    return Err(format!(
                        "fn{}: hole token %{} left with {n} refs",
                        self.fn_index,
                        hole.index()
                    ));
                }
            }
            // Linking a cell consumes the current hole token and the cell; the new
            // token it yields is bound by the enclosing `let`.
            ExprKind::HoleFill { hole, cell, .. } => {
                self.eval(cell, refs)?;
                self.consume(*hole, refs)?;
            }
            // Closing the spine consumes the hole token and the base value.
            ExprKind::HoleClose { hole, base } => {
                self.eval(base, refs)?;
                self.consume(*hole, refs)?;
            }
        }
        Ok(())
    }

    /// A projection base is an atom after A-normal form; borrow it.
    fn borrow_atom(&self, base: &CExpr, refs: &HashMap<LocalId, i64>) -> Result<(), String> {
        if let ExprKind::Local(x) = base.kind {
            self.borrow(x, refs)
        } else {
            // A non-atom base would be an owned temporary; A-normal form prevents
            // this, so its appearance is a lowering invariant violation.
            Err(format!("fn{}: projection base is not an atom", self.fn_index))
        }
    }
}
