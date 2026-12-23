//! Diagnostic-only transfer of unit test IR, including generated ownership graphs.

use super::{FunctionLocality, LocalityOperation, LocalityReason, LoweredDef, ReturnProvenance};
use fai_core::wire::{WireDef, def_to_wire};

fn definitions(input: &[LoweredDef]) -> Vec<WireDef> {
    input
        .iter()
        .map(|def| {
            let n = def.entry().params.len();
            def_to_wire(
                def,
                &|_| "M".into(),
                n,
                fai_core::FnAbi::register_uniform(n),
                Vec::new(),
                Default::default(),
                Default::default(),
            )
        })
        .collect()
}

const REASONS: &[LocalityReason] = {
    use LocalityReason::*;
    &[
        ProvenRoot,
        Immediate,
        Immortal,
        Input,
        Global,
        Call,
        Foreign,
        Published,
        Primitive,
        Projection,
        Representation,
        Merge,
        Loop,
        Destination,
        ResetLifetime,
        SummaryDepth,
        Limit,
    ]
};

fn reason(text: String) -> LocalityReason {
    REASONS.iter().copied().find(|r| format!("{r:?}") == text).expect("unknown locality reason")
}

#[track_caller]
pub(super) fn acquisitions(
    defs: &[LoweredDef],
    report: &FunctionLocality,
    program: bool,
) -> Vec<LocalityReason> {
    let values: Vec<_> = report
        .sites
        .iter()
        .filter(|s| s.operation == LocalityOperation::Dup)
        .map(|s| s.reason)
        .collect();
    if !fai_test_cases::enabled() {
        return values;
    }
    let kind = if program { "programAcquisitions" } else { "localAcquisitions" };
    let names: Vec<_> = values.iter().map(|r| format!("{r:?}")).collect();
    fai_test_cases::ownership(kind, definitions(defs), defs[0].def.name.as_str(), names)
        .into_iter()
        .map(reason)
        .collect()
}

#[track_caller]
pub(super) fn first(
    defs: &[LoweredDef],
    index: usize,
    program: bool,
    actual: LocalityReason,
) -> LocalityReason {
    if !fai_test_cases::enabled() {
        return actual;
    }
    reason(fai_test_cases::ownership(
        if program { "programFirst" } else { "localFirst" },
        definitions(defs),
        defs[index].def.name.as_str(),
        format!("{actual:?}"),
    ))
}

#[track_caller]
pub(super) fn result(defs: &[LoweredDef], index: usize) -> ReturnProvenance {
    use ReturnProvenance::*;
    let actual = super::analyze_program_locality(defs).summaries[index].result.clone();
    if !fai_test_cases::enabled() {
        return actual;
    }
    let value = match actual {
        Fresh => ("fresh", 0, vec![]),
        Input(i) => ("input", i, vec![]),
        Field { input, path } => ("field", input, path),
        Mixed => ("mixed", 0, vec![]),
        Unknown => ("unknown", 0, vec![]),
    };
    let (kind, input, path) = fai_test_cases::ownership(
        "programResult",
        definitions(defs),
        defs[index].def.name.as_str(),
        (value.0.to_string(), value.1, value.2),
    );
    match (kind.as_str(), input, path.is_empty()) {
        ("fresh", 0, true) => Fresh,
        ("input", i, true) => Input(i),
        ("field", _, false) => Field { input, path },
        ("mixed", 0, true) => Mixed,
        ("unknown", 0, true) => Unknown,
        _ => panic!("invalid result provenance"),
    }
}

#[track_caller]
pub(super) fn publishes(defs: &[LoweredDef], index: usize) -> Vec<bool> {
    let actual = super::analyze_program_locality(defs).summaries[index].may_publish.clone();
    if !fai_test_cases::enabled() {
        return actual;
    }
    fai_test_cases::ownership(
        "programPublishes",
        definitions(defs),
        defs[index].def.name.as_str(),
        actual,
    )
}

#[track_caller]
pub(super) fn budget(defs: &[LoweredDef]) -> (bool, bool) {
    let report = super::analyze_program_locality(defs);
    let actual = (report.converged, report.summaries[0].limited);
    if !fai_test_cases::enabled() {
        return actual;
    }
    fai_test_cases::ownership("programBudget", definitions(defs), defs[0].def.name.as_str(), actual)
}

#[track_caller]
pub(super) fn local_budget(def: &LoweredDef, actual: &FunctionLocality) -> (bool, usize) {
    let facts = (actual.limited, actual.sites.len());
    if !fai_test_cases::enabled() {
        return facts;
    }
    fai_test_cases::ownership(
        "localBudget",
        definitions(std::slice::from_ref(def)),
        def.def.name.as_str(),
        facts,
    )
}
