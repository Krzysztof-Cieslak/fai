//! Bounded proof that moving a value's last use cannot change resource cleanup.

use fai_db::{Db, SourceFile};
use fai_resolve::AdtRef;
use fai_types::{Con, RowEnd, Ty};
use rustc_hash::FxHashSet;

/// User-defined unions have ordinary Fai storage: the external native ABI
/// cannot manufacture a nominal union. Embedded declarations can instead
/// stand for host handles. Only known value types may cross this boundary.
fn opaque_value(db: &dyn Db, file: SourceFile, adt: AdtRef) -> bool {
    if !file.is_std(db) {
        return true;
    }
    let Some(module) = fai_resolve::module_name(db, file) else { return false };
    let name = adt.name.as_str();
    match (module.0.as_str(), name) {
        // Both storage forms retain only text, pairs, and integer offsets.
        ("TextPairs", "Table") => true,
        (
            module,
            "Url" | "Instant" | "Duration" | "LocalDate" | "LocalTime" | "LocalDateTime" | "Offset"
            | "OffsetDateTime" | "Period",
        ) => module == name,
        _ => false,
    }
}

/// Plain data suitable for local constructor reduction and borrowing scans.
/// An unknown representation, an incomplete declaration or exhausted budget
/// keeps the ordinary ownership boundaries.
pub fn resource_free(db: &dyn Db, ty: &Ty, budget: usize) -> bool {
    Check { db: Some(db), remaining: budget, result: false, active: FxHashSet::default() }.visit(ty)
}

/// Separating a Result tag from its payload can release the payload before a
/// later tag test. The Result transport also supports uniform Prelude options;
/// an ordinary local tuple without a database cannot assume their identity.
pub(crate) fn plain_result_value(db: Option<&dyn Db>, ty: &Ty) -> bool {
    Check { db, remaining: 256, result: true, active: FxHashSet::default() }.visit(ty)
}

struct Check<'a> {
    db: Option<&'a dyn Db>,
    remaining: usize,
    result: bool,
    active: FxHashSet<AdtRef>,
}

impl Check<'_> {
    fn visit(&mut self, ty: &Ty) -> bool {
        if self.remaining == 0 {
            return false;
        }
        self.remaining -= 1;
        match ty {
            Ty::Unit
            | Ty::Con(Con::Int | Con::Float | Con::Bool | Con::Char | Con::String | Con::Bytes) => {
                true
            }
            Ty::App(head, item) => {
                let container = match head.as_ref() {
                    Ty::Con(Con::List | Con::Array) => true,
                    Ty::Adt(adt) if self.result => {
                        adt.name.as_str() == "Option"
                            && Some(adt.file) == self.db.and_then(fai_resolve::prelude_source)
                    }
                    _ => false,
                };
                container && self.visit(item)
            }
            Ty::Tuple(fields) => fields.iter().all(|field| self.visit(field)),
            Ty::Record(row) if row.tail == RowEnd::Closed => {
                row.fields.iter().all(|(_, field)| self.visit(field))
            }
            Ty::Adt(adt) => self.union(*adt),
            _ => false,
        }
    }

    fn union(&mut self, adt: AdtRef) -> bool {
        // A back-edge has no new fields to check. Its original visit must
        // still prove every other field and alternative before succeeding.
        if self.active.contains(&adt) {
            return true;
        }
        let Some(db) = self.db else { return false };
        let Some(file) = db.source_file(adt.file) else { return false };
        let decls = fai_resolve::type_decls(db, file);
        let Some(info) = decls.type_named(adt.name) else { return false };
        // Opaque values stay intact in a Result. Check every hidden field for
        // observable cleanup, without exposing the representation to callers.
        if (info.opaque && !(self.result && opaque_value(db, file, adt)))
            || info.is_alias
            || !info.params.is_empty()
            || info.ctors.is_empty()
            || info.ctors.len() > self.remaining
        {
            return false;
        }
        self.remaining -= info.ctors.len();
        self.active.insert(adt);
        let plain = info.ctors.iter().all(|name| {
            let Some(ctor) = decls.ctor(*name) else { return false };
            let Some(scheme) = fai_types::constructor_scheme(db, file, *name) else { return false };
            let repr = crate::representation::runtime_type(db, &scheme.ty);
            let mut ty = &repr;
            for _ in 0..ctor.arity {
                let Ty::Arrow(input, output, _) = ty else { return false };
                if !self.visit(input) {
                    return false;
                }
                ty = output;
            }
            true
        });
        self.active.remove(&adt);
        plain
    }
}
