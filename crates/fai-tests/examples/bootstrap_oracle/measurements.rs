//! Reference work counts and same-source allocation controls.

use std::time::Instant;

use fai_db::{AllocationControl, Db, FaiDatabase, SourceFile};
use fai_runtime as rt;
use fai_syntax::Symbol;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::Result;

fn source(db: &mut FaiDatabase, path: &str, text: String) -> Result<SourceFile> {
    if let Some(id) = db.id_for_path(path.as_ref())
        && let Some(file) = db.source_file(id)
        && file.text(db) == &text
    {
        return Ok(file);
    }
    let id = db.add_source(path.into(), text);
    db.source_file(id).ok_or_else(|| format!("missing input {path}").into())
}

fn edits(fillers: usize) -> Result<Value> {
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let mut inputs = Vec::new();
    for index in 0..fillers {
        let name = format!("F{index}");
        let file = source(
            &mut db,
            &format!("{name}.fai"),
            format!("module {name}\npublic f : Int -> Int\nlet f x = x + {index}\n"),
        )?;
        inputs.push((file, Symbol::intern("f")));
    }
    inputs.push((
        source(
            &mut db,
            "Probe.fai",
            "module Probe\npublic probe : Int -> Int\nlet probe x = Helper.helper x\n".into(),
        )?,
        Symbol::intern("probe"),
    ));
    let mut rows = Vec::new();
    db.enable_event_log();
    let mut previous = Vec::new();
    for (name, body, count) in [
        ("cold", "x + 1", fillers + 2),
        ("unchanged", "x + 1", 0),
        ("body", "x + 2", 1),
        ("comment", "x + 2 // λ", 0),
        ("borrow", "0", 2),
        ("restore", "x + 1", 2),
    ] {
        let helper = source(
            &mut db,
            "Helper.fai",
            format!("module Helper\npublic helper : Int -> Int\nlet helper x = {body}\n"),
        )?;
        let mut selected = inputs.clone();
        selected.push((helper, Symbol::intern("helper")));
        db.take_events();
        let start = Instant::now();
        for &(file, _) in &selected {
            fai_types::check_file(&db, file);
        }
        let check_ns = start.elapsed().as_nanos();
        let start = Instant::now();
        let objects: Vec<_> = selected
            .iter()
            .map(|&(file, symbol)| fai_driver::object_code(&db, file, symbol, false))
            .collect();
        let elapsed = start.elapsed().as_nanos();
        let events = db.take_events();
        let runs = |q: &str| events.iter().filter(|e| e.contains(q)).count();
        if runs("object_code") != count
            || (name == "unchanged" && runs("infer_scc_query") != 0)
            || (name == "cold" && runs("infer_scc_query") < selected.len())
        {
            return Err(format!("unexpected work after {name}: {events:?}").into());
        }
        if name == "cold" {
            previous.clone_from(&objects);
        } else if name == "restore" && objects != previous {
            return Err("restoring the original body changed the object bytes".into());
        }
        rows.push(json!({
            "edit": name, "objects": runs("object_code"), "inference": runs("infer_scc_query"),
            "borrowing": runs("borrow_signature"), "reuse": runs("reuse_signature"),
            "checkNs": check_ns, "objectNs": elapsed
        }));
    }
    Ok(json!({"unrelatedModules": fillers, "revisions": rows}))
}

fn controls() -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for case in fai_tests::allocation_design::CASES {
        let mut db = FaiDatabase::new();
        fai_types::std_lib::load_std(&mut db);
        let text = format!("{}\npublic main : Runtime -> Unit\nlet main r = ()\n", case.source);
        let hash = format!("{:x}", Sha256::digest(text.as_bytes()));
        let file = source(&mut db, "Control.fai", text)?;
        for (mode, control) in [
            ("enabled", AllocationControl::Enabled),
            (case.control_name, fai_tests::allocation_control(case)),
            ("restored", AllocationControl::Enabled),
        ] {
            db.set_allocation_control(control);
            let mut program = fai_driver::jit_compile(&db, file)
                .map_err(|errors| format!("{}: {errors:?}", case.name))?;
            let function = program.function(Symbol::intern("run")).ok_or("missing run")?;
            for &input in case.inputs {
                let before = (rt::live_count(), rt::live_bytes());
                rt::reset_allocations();
                let result = rt::apply(function, &[rt::make_int(input)]);
                let answer = rt::read_int(result);
                rt::fai_drop(result);
                if answer != (case.expected)(input)
                    || before != (rt::live_count(), rt::live_bytes())
                {
                    return Err(format!(
                        "{} {mode} {input}: wrong answer or leaked values",
                        case.name
                    )
                    .into());
                }
                rows.push(json!({
                    "source": hash, "case": case.name, "mode": mode, "input": input, "answer": answer,
                    "allocations": rt::allocations(), "allocatedBytes": rt::allocated_bytes(),
                    "arrayCopies": rt::array_copies(), "stringCopies": rt::string_copies(),
                    "peakLiveBytes": rt::peak_live_bytes(), "peakBackingBytes": rt::allocation_stats::peak_bytes(),
                    "retainedBackingBytes": rt::allocation_stats::current().total()
                }));
            }
        }
    }
    Ok(rows)
}

pub(super) fn baseline() -> Result<Value> {
    if !rt::ALLOCATION_STATS_ENABLED {
        return Err("reference controls need allocation counters".into());
    }
    Ok(json!({
        "schemaVersion": 1, "compiler": fai_driver::build_info(),
        "work": [edits(5)?, edits(50)?], "domain": "fai-object-storage-v1",
        "jitControls": controls()?, "processPeakRssKiB": fai_tests::peak_rss_kib(),
    }))
}
