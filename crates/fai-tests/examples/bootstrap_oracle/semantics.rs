//! Canonical type and ownership observations for a single local module group.

use std::collections::BTreeMap;

use fai_db::{Db, FaiDatabase};
use fai_syntax::Symbol;
use fai_syntax::ast::Visibility;
use fai_types::{Ty, render_canonical};
use serde_json::json;

use super::Result;

pub(super) fn observe(structural: bool) -> Result<()> {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let mut files = Vec::new();
    for path in std::env::args().skip(2) {
        let text = std::fs::read_to_string(&path)?;
        let id = db.add_source(path.into(), text);
        files.push(db.source_file(id).ok_or("missing source")?);
    }
    if files.is_empty() {
        return Err("semantics expects one or more source files".into());
    }
    let checked = fai_driver::check(&db, &files);
    if !checked.ok {
        return Err(format!("type checking failed: {:?}", checked.diagnostics).into());
    }
    let prelude = fai_resolve::prelude_module_file(&db).ok_or("missing Prelude")?;
    let runtime = fai_types::def_type(&db, prelude, Symbol::intern("defaultRuntime"));
    let mut definitions = BTreeMap::new();
    for file in files {
        let parsed = fai_syntax::parse(&db, file);
        let scope = parsed.module.name.ok_or("expected a module header")?;
        for info in &fai_resolve::module_defs(&db, file).defs {
            let name = format!("{scope}.{}", info.name);
            if structural {
                let mut observed = fai_tests::observed_types::binding(&db, file, info.name);
                observed["visibility"] = json!(match info.visibility {
                    Visibility::Private => "private",
                    Visibility::Internal => "internal",
                    Visibility::Public => "public",
                });
                if definitions.insert(name, observed).is_some() {
                    return Err("duplicate definition".into());
                }
                continue;
            }
            let signature = fai_types::def_type(&db, file, info.name);
            let mut locals = fai_types::def_local_types(&db, file, info.name);
            // Stable sort retains the order of successive bindings of one
            // name. Render the vector together to preserve shared variables.
            locals.sort_by(|a, b| a.0.cmp(&b.0));
            let (names, types): (Vec<_>, Vec<_>) = locals.into_iter().unzip();
            let owned = fai_rc::rc_emit(&db, file, info.name);
            fai_rc::check_rc(&owned, &|callee, nargs| {
                if let Some(source) = db.source_file(callee.file) {
                    let loans = fai_rc::borrow_signature(&db, source, callee.name);
                    if loans.exploitable_at(nargs) {
                        return loans.0;
                    }
                }
                vec![false; nargs]
            })
            .map_err(|message| format!("{name}: {message}"))?;
            let result = json!({
                "type": render_canonical(&signature.ty),
                "names": names,
                "locals": render_canonical(&Ty::Tuple(types)),
                "borrowed": fai_rc::borrow_signature(&db, file, info.name).0,
                "owned": fai_core::pretty_def(&owned),
            });
            if definitions.insert(name, result).is_some() {
                return Err("duplicate definition".into());
            }
        }
    }
    println!(
        "{}",
        json!({
            "schemaVersion": 1,
            "compiler": fai_driver::build_info(),
            "runtime": render_canonical(&runtime.ty),
            "definitions": definitions
        })
    );
    Ok(())
}
