//! Compiler-independent type trees for valid source fixtures. Keep declarations
//! qualified by their owning module and preserve sharing separately for each
//! kind of variable. Rendering only the printed names would lose both facts.

use std::collections::BTreeMap;

use fai_db::{Db, SourceFile};
use fai_span::SourceId;
use fai_syntax::Symbol;
use fai_types::{EffEnd, EffectRow, RowEnd, Ty};
use serde_json::{Value, json};

fn qualified(db: &dyn Db, file: SourceId, name: Symbol) -> String {
    let source = db.source_file(file).expect("nominal type has a declaring source");
    let module = fai_resolve::module_name(db, source).expect("nominal type has a declaring module");
    format!("{}.{name}", module.0)
}

fn effect(db: &dyn Db, row: &EffectRow) -> Value {
    let mut labels: Vec<_> = row
        .labels
        .iter()
        .map(|id| {
            let key = qualified(db, id.file, id.name);
            key.strip_prefix("Prelude.").unwrap_or(&key).to_owned()
        })
        .collect();
    labels.sort();
    let mut args = Vec::new();
    if let EffEnd::Open(id) = row.tail {
        let parameter = json!(["parameter", ["effect", id.0]]);
        if labels.is_empty() {
            return parameter;
        }
        args.push(parameter);
    }
    json!(["apply", format!("!{}", labels.join(",")), args])
}

fn tree(db: &dyn Db, ty: &Ty) -> Value {
    let mut args = Vec::new();
    let mut head = ty;
    while let Ty::App(f, argument) = head {
        args.push(tree(db, argument));
        head = f;
    }
    args.reverse();
    match head {
        Ty::Var(id) => json!(["parameter", ["value", id.0]]),
        Ty::Con(con) => json!(["apply", con.name(), args]),
        Ty::Unit => json!(["apply", "Unit", []]),
        Ty::Adt(id) => json!(["apply", qualified(db, id.file, id.name), args]),
        Ty::Interface(id) => json!(["apply", qualified(db, id.file, id.name), args]),
        Ty::EffectArg(row) => effect(db, row),
        Ty::Arrow(input, output, row) => {
            json!(["apply", "->", [tree(db, input), effect(db, row), tree(db, output)]])
        }
        Ty::Tuple(items) => {
            let fields: Vec<_> = items.iter().map(|item| tree(db, item)).collect();
            json!(["apply", "*", fields])
        }
        Ty::Record(record) => {
            let (labels, mut fields): (Vec<_>, Vec<_>) =
                record.fields.iter().map(|(name, ty)| (name.as_str(), tree(db, ty))).unzip();
            let prefix = match record.tail {
                RowEnd::Closed => "#=",
                RowEnd::Open(id) => {
                    fields.push(json!(["parameter", ["row", id.0]]));
                    "#+"
                }
            };
            json!(["apply", format!("{prefix}{}", labels.join(",")), fields])
        }
        Ty::App(..) | Ty::Error => panic!("invalid type in a clean fixture"),
    }
}

/// Observe one definition without losing the identities of its types or
/// renumbering variables independently in each local binding.
#[must_use]
pub fn binding(db: &dyn Db, file: SourceFile, name: Symbol) -> Value {
    let signature = fai_types::def_type(db, file, name);
    let locals = fai_types::def_local_types(db, file, name);
    let solved: Vec<_> = locals.iter().map(|(label, ty)| (label, tree(db, ty))).collect();
    json!({"value": tree(db, &signature.ty), "locals": solved})
}

/// Structural observations for all the bindings of a checked source fixture.
#[must_use]
pub fn definitions(outcome: &crate::CheckOutcome) -> BTreeMap<String, Value> {
    outcome
        .types
        .keys()
        .map(|name| (name.clone(), binding(&outcome.db, outcome.file, Symbol::intern(name))))
        .collect()
}
