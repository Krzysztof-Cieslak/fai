//! Observe the operations on each test's constraint graph. Cloning a graph
//! also clones its history, so the two sides of a guard can be replayed independently.

use super::{CExpr, K, Lit, LocalId, Term};

#[derive(Clone, Default)]
pub(super) struct Bounds {
    inner: super::Bounds,
    events: Vec<String>,
}

fn term(value: Term) -> String {
    match value {
        Term::Zero => "n0".into(),
        Term::Int(id) => format!("r{}", id.index()),
        Term::Len(id) => format!("l{}", id.index()),
    }
}

fn atom(expr: &CExpr) -> String {
    match &expr.kind {
        K::Local(id) => term(Term::Int(*id)),
        K::Lit(Lit::Int(n)) => format!("n{n}"),
        _ => panic!("unrecognized bounds test atom"),
    }
}

impl Bounds {
    pub(super) fn new() -> Self {
        Self { inner: super::Bounds::new(), events: Vec::new() }
    }

    pub(super) fn transfer_let(&mut self, id: LocalId, expr: &CExpr) {
        self.inner.transfer_let(id, expr);
        if fai_test_cases::enabled() {
            let rhs = match &expr.kind {
                K::Prim { op, args } => {
                    let atoms = args.iter().map(atom).collect::<Vec<_>>().join(" ");
                    format!("{op:?} {atoms}")
                }
                _ => format!("literal {}", atom(expr)),
            };
            self.events.push(format!("bind {} {rhs}", id.index()));
        }
    }

    pub(super) fn refine(&mut self, cond: &CExpr, taken: bool) {
        self.inner.refine(cond, taken);
        self.events.push(format!("guard {} {taken}", atom(cond)));
    }

    pub(super) fn add_edge(&mut self, left: Term, right: Term, offset: i64) {
        self.inner.add_edge(left, right, offset);
        self.events.push(format!("edge {} {} {offset}", term(left), term(right)));
    }

    pub(super) fn set_ge(&mut self, key: Term, minimum: i64) {
        self.inner.set_ge(key, minimum);
        self.events.push(format!("minimum {} {minimum}", term(key)));
    }

    pub(super) fn set_const(&mut self, key: Term, value: i64) {
        self.inner.set_const(key, value);
        self.events.push(format!("constant {} {value}", term(key)));
    }

    #[track_caller]
    pub(super) fn bound(&self, left: Term, right: Term) -> Option<i64> {
        let question = format!("bound {} {}", term(left), term(right));
        fai_test_cases::bounds(&self.events, None, &question, self.inner.bound(left, right))
    }

    #[track_caller]
    pub(super) fn entails_le(&self, left: Term, right: Term, offset: i64) -> bool {
        let question = format!("entails {} {} {offset}", term(left), term(right));
        fai_test_cases::bounds(
            &self.events,
            None,
            &question,
            self.inner.entails_le(left, right, offset),
        )
    }

    #[track_caller]
    pub(super) fn entails_nonneg(&self, key: Term) -> bool {
        let question = format!("nonnegative {}", term(key));
        fai_test_cases::bounds(&self.events, None, &question, self.inner.entails_nonneg(key))
    }

    #[track_caller]
    pub(super) fn integer_in_range(&self, value: &CExpr, minimum: i64, maximum: i64) -> bool {
        let question = format!("range {} {minimum} {maximum}", atom(value));
        fai_test_cases::bounds(
            &self.events,
            None,
            &question,
            self.inner.integer_in_range(value, minimum, maximum),
        )
    }

    #[track_caller]
    fn index(&self, array: LocalId, at: &CExpr, witness: Option<i64>) -> bool {
        let question = format!("index {} {}", term(Term::Len(array)), atom(at));
        fai_test_cases::bounds(
            &self.events,
            witness,
            &question,
            self.inner.index_in_bounds(array, at),
        )
    }

    #[track_caller]
    pub(super) fn index_trial(&self, array: LocalId, at: &CExpr, witness: i64) -> bool {
        self.index(array, at, Some(witness))
    }

    #[track_caller]
    pub(super) fn index_in_bounds(&self, array: LocalId, at: &CExpr) -> bool {
        self.index(array, at, None)
    }
}
