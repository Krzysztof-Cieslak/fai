//! Replay the Fai compiler's block-local ownership programs through `fai_rc`.
//!
//! Each control edge has an explicit set of outgoing owners. An incoming loan
//! also returns its original owner on every path. Synthetic applications model
//! the read/consume mask of an instruction; its scalar result, if any, is
//! immediately discarded. This transport is used only by the test oracle.

use std::collections::{BTreeMap, BTreeSet};

use fai_core::ir::Lit;
use fai_core::wire::{
    WireBundle, WireClosureAlloc, WireDef, WireDefId, WireExpr, WireExprKind as K, WireFn, WireTy,
    from_wire,
};
use serde::Deserialize;
use serde_json::json;

use super::Result;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Program {
    schema_version: u32,
    definitions: BTreeMap<String, Vec<Function>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Function {
    id: i64,
    borrowed: Vec<bool>,
    blocks: Vec<Block>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Block {
    id: usize,
    params: Vec<u32>,
    paths: Vec<Tail>,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tail {
    drops: Vec<u32>,
    transfers: Vec<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
enum Step {
    Dup(u32),
    Drop(u32),
    Reset(u32, u32),
    Eval { result: u32, raw: bool, operands: Vec<(u32, bool)>, reuse: Option<u32> },
}

fn expr(kind: K) -> WireExpr {
    WireExpr { kind, ty: WireTy::Error }
}

fn local(id: u32) -> WireExpr {
    expr(K::Local(id))
}

fn drop_owner(local: u32, body: WireExpr) -> WireExpr {
    expr(K::Drop { local, body: Box::new(body) })
}

fn exit(path: &Tail) -> WireExpr {
    let values =
        expr(K::Spread { components: path.transfers.iter().copied().map(local).collect() });
    path.drops.iter().rev().fold(values, |body, &id| drop_owner(id, body))
}

fn action(body: WireExpr, step: &Step) -> WireExpr {
    match step {
        Step::Dup(id) => expr(K::Dup { local: *id, body: Box::new(body) }),
        Step::Drop(id) => drop_owner(*id, body),
        Step::Reset(id, token) => {
            expr(K::Reset { value: Box::new(local(*id)), token: *token, body: Box::new(body) })
        }
        Step::Eval { result, raw, operands, reuse } => {
            let mask: String =
                operands.iter().map(|&(_, read)| if read { 'r' } else { 'c' }).collect();
            let target = WireDefId { module: "Instructions".into(), name: format!("op{mask}") };
            let call = expr(K::App {
                func: Box::new(expr(K::Global(target))),
                args: operands.iter().map(|&(id, _)| local(id)).collect(),
                reuse: reuse.iter().copied().map(Some).collect(),
                alloc: WireClosureAlloc::Heap,
            });
            let next = if *raw { drop_owner(*result, body) } else { body };
            expr(K::Let { local: *result, value: Box::new(call), body: Box::new(next) })
        }
    }
}

fn verify(block: &Block) -> Result<()> {
    if block.params.iter().collect::<BTreeSet<_>>().len() != block.params.len() {
        return Err("duplicate incoming owner".into());
    }
    // Each action creates up to two nested expressions. A large shared
    // continuation needs more stack for reconstruction, checking and drop.
    // Keep it as one block so the reference sees every use of each owner.
    let cleanup = block.paths.iter().map(|path| path.drops.len()).max().unwrap_or(0);
    let depth = block.steps.len().saturating_add(cleanup);
    if depth > 1024 {
        return Err("block exceeds the reference interpreter depth limit".into());
    }
    if depth > 512 {
        let result = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(64 * 1024 * 1024)
                .spawn_scoped(scope, || interpret(block).map_err(|error| error.to_string()))
                .map(|worker| worker.join())
        })?;
        result.map_err(|_| "ownership interpreter panicked")??;
        return Ok(());
    }
    interpret(block)
}

fn interpret(block: &Block) -> Result<()> {
    let tail = match block.paths.as_slice() {
        [single] => exit(single),
        [left, right] => expr(K::If {
            cond: Box::new(expr(K::Lit(Lit::Bool(true)))),
            then: Box::new(exit(left)),
            els: Box::new(exit(right)),
        }),
        _ => return Err("expected one or two control-flow paths".into()),
    };
    let body = block.steps.iter().rev().fold(tail, action);
    let id = WireDefId { module: "Ownership".into(), name: "block".into() };
    let arity = block.params.len();
    let def = WireDef {
        id: id.clone(),
        arity,
        abi: fai_core::FnAbi::register_uniform(arity),
        fns: vec![WireFn { params: block.params.clone(), captures: vec![], body }],
        entry_borrowed: vec![false; arity],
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
    fai_rc::check_rc(&rebuilt.defs[0], &|callee, _| {
        callee.name.as_str().bytes().skip(2).map(|c| c == b'r').collect()
    })?;
    Ok(())
}

pub(super) fn check() -> Result<()> {
    let program: Program = serde_json::from_reader(std::io::stdin().lock())?;
    if program.schema_version != 1 || program.definitions.is_empty() {
        return Err("invalid ownership report".into());
    }
    let mut blocks = 0;
    for (name, functions) in &program.definitions {
        if functions.first().is_none_or(|f| f.id != -1) {
            return Err(format!("{name}: missing entry").into());
        }
        for function in functions {
            if function.blocks.is_empty() || function.borrowed.len() > 256 {
                return Err(format!("{name}: invalid function").into());
            }
            for block in &function.blocks {
                verify(block)
                    .map_err(|e| format!("{name} fn{} block{}: {e}", function.id, block.id))?;
                blocks += 1;
            }
        }
    }
    println!("{}", json!({"schemaVersion": 1, "blocks": blocks}));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long_block() -> Block {
        Block {
            id: 0,
            params: vec![0],
            steps: (0..512).flat_map(|_| [Step::Dup(0), Step::Drop(0)]).collect(),
            paths: vec![Tail { drops: Vec::new(), transfers: vec![0] }],
        }
    }

    #[test]
    fn the_original_owner_survives_a_long_continuation() {
        verify(&long_block()).unwrap();
    }

    #[test]
    fn an_unbalanced_last_use_is_still_rejected() {
        let mut block = long_block();
        block.steps.pop();
        assert_eq!(
            verify(&block).unwrap_err().to_string(),
            "fn0: local %0 left with 1 refs at exit"
        );
    }

    #[test]
    fn a_raw_result_and_its_drop_fit_at_the_maximum_depth() {
        let mut block = long_block();
        block.steps = (1..=1024)
            .map(|result| Step::Eval { result, raw: true, operands: vec![(0, true)], reuse: None })
            .collect();
        verify(&block).unwrap();
    }

    #[test]
    fn edge_cleanup_contributes_to_the_depth_bound() {
        let mut block = long_block();
        block.paths[0].drops.push(0);
        assert!(verify(&block).unwrap_err().to_string().contains("depth limit"));
    }
}
