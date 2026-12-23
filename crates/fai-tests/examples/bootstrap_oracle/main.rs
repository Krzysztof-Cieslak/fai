//! Observations from the Rust implementation for comparison with the Fai compiler.

use std::collections::BTreeSet;
use std::error::Error;
use std::io::{self, BufRead, Write};

use camino::Utf8Path;
use fai_core::wire::{WireBundle, WireExprKind as K};
use fai_driver::{ProjectOptions, Session};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

mod measurements;
mod native;
mod ownership;
mod semantics;
mod syntax;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn observe_files() -> Result<()> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    writeln!(out, "{}", json!({"schemaVersion": 1, "compiler": fai_driver::build_info()}))?;
    for line in io::stdin().lock().lines() {
        let path: String = serde_json::from_str(&line?)?;
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
        let row = json!({
            "path": path,
            "sha256": format!("{:x}", Sha256::digest(text.as_bytes())),
            "observation": syntax::observe(&text),
        });
        serde_json::to_writer(&mut out, &row)?;
        writeln!(out)?;
    }
    out.flush()?;
    Ok(())
}

fn native_inputs(bundle: &WireBundle) -> Value {
    let mut primitives = BTreeSet::new();
    let mut foreign = BTreeSet::new();
    let mut work = Vec::new();
    let mut definitions = BTreeSet::new();
    for def in &bundle.defs {
        definitions.insert((&def.id.module, &def.id.name));
        for f in def.fns.iter().chain(&def.reuse_entry) {
            work.push(&f.body);
        }
    }
    while let Some(expr) = work.pop() {
        match &expr.kind {
            K::Prim { op, args } => {
                primitives.insert(format!("{op:?}"));
                work.extend(args);
            }
            K::Foreign { symbol, args, marshalled } => {
                foreign.insert((symbol, *marshalled));
                work.extend(args);
            }
            K::App { func, args, .. } => {
                work.push(func);
                work.extend(args);
            }
            K::If { cond, then, els } => {
                work.push(cond);
                work.push(then);
                work.push(els);
            }
            K::Let { value, body, .. }
            | K::LetMany { value, body, .. }
            | K::Reset { value, body, .. } => {
                work.push(value);
                work.push(body);
            }
            K::MakeData { args, .. } | K::Recur { args } | K::Spread { components: args } => {
                work.extend(args)
            }
            K::DataTag { base, .. } | K::DataField { base, .. } | K::HoleClose { base, .. } => {
                work.push(base)
            }
            K::FreeReuse { body, .. }
            | K::Dup { body, .. }
            | K::Drop { body, .. }
            | K::Join { body, .. }
            | K::HoleStart { body, .. } => work.push(body),
            K::HoleFill { cell, .. } => work.push(cell),
            K::Lit(_) | K::Local(_) | K::Global(_) | K::MakeClosure { .. } | K::Error => {}
        }
    }
    json!({"entry": bundle.entry, "runtime": bundle.runtime, "definitions": definitions,
           "primitives": primitives, "foreign": foreign, "concurrent": bundle.concurrent})
}

fn inventory() -> Result<Value> {
    let session = Session::open_with_options(
        "compiler".into(),
        ProjectOptions { no_local: true, locked: true, offline: true, ..Default::default() },
    )?;
    let db = session.db();
    let entry = session.entry_file(Utf8Path::new("src/Main.fai"))?;
    let mut files = session.user_files();
    files.extend(db.all_source_files().into_iter().filter(|file| file.is_std(db)));
    let checked = fai_driver::check(db, &files);
    if !checked.ok {
        return Err(format!("type checking failed: {:?}", checked.diagnostics).into());
    }
    let mut sources = BTreeSet::new();
    for file in files {
        let text = file.text(db);
        sources.insert((
            file.path(db).as_str(),
            file.is_std(db),
            format!("{:x}", Sha256::digest(text.as_bytes())),
        ));
    }
    let result = fai_driver::build_run_bundle(db, entry);
    let bundle = result.bundle.ok_or_else(|| format!("cannot lower: {:?}", result.diagnostics))?;
    Ok(json!({
        "schemaVersion": 1, "compiler": fai_driver::build_info(),
        "checked": sources, "intrinsics": fai_resolve::intrinsics::INTRINSICS,
        "reachable": native_inputs(&bundle),
    }))
}

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("syntax") => observe_files(),
        Some("inventory") => {
            println!("{}", inventory()?);
            Ok(())
        }
        Some("baseline") => {
            println!("{}", measurements::baseline()?);
            Ok(())
        }
        Some("kernel") => native::export(),
        Some("verify-rc") => native::verify(),
        Some("verify-blocks") => ownership::check(),
        Some("semantics") => semantics::observe(false),
        Some("bindings") => semantics::observe(true),
        _ => Err(
            "expected syntax, semantics, bindings, inventory, baseline, kernel, verify-rc or verify-blocks"
                .into(),
        ),
    }
}
