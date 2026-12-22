//! Export an isolated typed list function and produce its reference object.

use fai_core::ir::{CExpr, ExprKind as K, FieldIndex, Lit};
use fai_core::wire::{WireBundle, WireDef, WireDefId, WireFn, def_to_wire, from_wire};
use fai_db::{Db, FaiDatabase};
use fai_syntax::Symbol;
use serde_json::json;

use super::Result;

// Postorder transport for the small expression subset exercised here. Keep
// all branches, tags, binders and field indices. The Fai consumer decides
// whether a loop transformation is legal and inserts ownership operations.
fn postfix(e: &CExpr, owner: fai_resolve::DefId, out: &mut Vec<String>) -> Result<()> {
    let line = match &e.kind {
        K::Local(id) => format!("local {}", id.index()),
        K::Lit(Lit::Int(value)) => format!("int {value}"),
        K::DataTag { base, niche: None } => {
            postfix(base, owner, out)?;
            "tag".into()
        }
        K::DataField { base, index: FieldIndex::Const(i), niche: None, scalar: false } => {
            postfix(base, owner, out)?;
            format!("field {i}")
        }
        K::Prim { op, args } if args.len() == 2 => {
            for arg in args {
                postfix(arg, owner, out)?;
            }
            format!("prim {op:?}")
        }
        K::App { func, args, reuse, .. }
            if reuse.is_empty()
                && args.len() == 1
                && matches!(func.kind, K::Global(id) if id == owner) =>
        {
            postfix(&args[0], owner, out)?;
            "self".into()
        }
        K::Let { local, value, body } => {
            postfix(value, owner, out)?;
            postfix(body, owner, out)?;
            format!("let {}", local.index())
        }
        K::If { cond, then, els } => {
            postfix(cond, owner, out)?;
            postfix(then, owner, out)?;
            postfix(els, owner, out)?;
            "if".into()
        }
        K::MakeData { tag, args, reuse: None, scalars: 0, niche: None }
            if e.ty == fai_types::Ty::list(fai_types::Ty::int()) =>
        {
            for arg in args {
                postfix(arg, owner, out)?;
            }
            format!("data {tag} {}", args.len())
        }
        K::Error => "error".into(),
        _ => return Err("unsupported expression in list fixture".into()),
    };
    out.push(line);
    Ok(())
}

pub(super) fn export() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(2).collect();
    let [path, name, output] = args.as_slice() else {
        return Err("kernel expects SOURCE FUNCTION OUTPUT".into());
    };
    let mut db = FaiDatabase::new();
    fai_types::std_lib::load_std(&mut db);
    let id = db.add_source(path.into(), std::fs::read_to_string(path)?);
    let file = db.source_file(id).ok_or("missing source")?;
    let checked = fai_driver::check(&db, &[file]);
    if !checked.ok {
        return Err(format!("{:?}", checked.diagnostics).into());
    }
    let symbol = Symbol::intern(name);
    if fai_resolve::module_defs(&db, file).get(symbol).is_none() {
        return Err(format!("missing function {name}").into());
    }
    let core = fai_core::core(&db, file, symbol);
    let owned = fai_rc::rc_emit(&db, file, symbol);
    let list = fai_types::Ty::list(fai_types::Ty::int());
    let signature = fai_types::def_type(&db, file, symbol);
    if signature.ty != fai_types::Ty::arrow(list.clone(), list)
        || core.entry().params.len() != 1
        || core.fns.len() != 1
        || owned.borrows_any()
        || owned.referenced_globals().iter().any(|def| *def != core.def)
    {
        return Err("expected a closed, owned List Int -> List Int function".into());
    }
    fai_rc::check_rc(&owned, &|_, count| vec![false; count])?;
    let mut instructions = vec![format!("list-int-v1 {name} {}", core.entry().params[0].index())];
    postfix(&core.entry().body, core.def, &mut instructions)?;
    let abi = fai_core::abi_of(&db, core.def);
    let bytes = fai_codegen::object_for_def(
        &owned,
        &|def| def.name.as_str().to_owned(),
        &|_| 1,
        &|_| (*abi).clone(),
        &|_| vec![false],
        &fai_codegen::Bce::none(),
    );
    let wire = |def| {
        def_to_wire(
            def,
            &|_| "Kernel".to_owned(),
            1,
            (*abi).clone(),
            Vec::new(),
            Default::default(),
            Default::default(),
        )
    };
    std::fs::write(output, bytes)?;
    println!(
        "{}",
        json!({
            "schemaVersion": 1, "compiler": fai_driver::build_info(),
            "core": wire(&core), "owned": wire(&owned),
            "input": instructions.join("\n"),
            "coreText": fai_core::pretty_def(&core), "ownedText": fai_core::pretty_def(&owned)
        })
    );
    Ok(())
}

/// Check the exact ownership operations produced by the independent emitter.
pub(super) fn verify() -> Result<()> {
    let function: WireFn = serde_json::from_reader(std::io::stdin().lock())?;
    if function.params != [0] || !function.captures.is_empty() {
        return Err("invalid list function entry".into());
    }
    let id = WireDefId { module: "Kernel".into(), name: "transform".into() };
    let def = WireDef {
        id: id.clone(),
        arity: 1,
        abi: fai_core::FnAbi::register_uniform(1),
        fns: vec![function],
        entry_borrowed: vec![false],
        reuse_entry: None,
        reuse_sig: vec![],
        entry_spread_params: vec![],
        data_shapes: vec![],
        bounds_entry: Default::default(),
        bounds_result: Default::default(),
    };
    let bundle = WireBundle {
        entry: id.clone(),
        runtime: id,
        defs: vec![def],
        libraries: vec![],
        concurrent: false,
    };
    let rebuilt = from_wire(&bundle);
    fai_rc::check_rc(&rebuilt.defs[0], &|_, count| vec![false; count])?;
    Ok(())
}
