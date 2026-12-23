//! Send the actual classification inputs to the test driver. In particular,
//! projecting an array to its worker type here would already decide whether
//! the array is a leaf, the very fact the assertion needs to observe.

use super::{AggField, DropPlan, FieldDrop};
use fai_types::{RowEnd, Ty};

fn describe(ty: &Ty, output: &mut Vec<String>) {
    let token = match ty {
        Ty::Var(id) => format!("var:{}", id.0),
        Ty::Error => "error".into(),
        Ty::Unit => "Unit".into(),
        Ty::Con(name) => name.name().into(),
        Ty::Adt(adt) => format!("M.{}", adt.name),
        Ty::App(head, arg) => {
            describe(head, output);
            describe(arg, output);
            "apply".into()
        }
        Ty::Arrow(left, right, effect) if effect.is_pure() => {
            describe(left, output);
            describe(right, output);
            "arrow".into()
        }
        Ty::Tuple(items) => {
            for item in items {
                describe(item, output);
            }
            format!("tuple:{}", items.len())
        }
        Ty::Record(row) => {
            let mut labels = Vec::new();
            for (label, ty) in &row.fields {
                describe(ty, output);
                labels.push(label.as_str());
            }
            let fields = labels.join(",");
            match row.tail {
                RowEnd::Open(id) => format!("open:{}:{fields}", id.0),
                RowEnd::Closed => format!("closed:{fields}"),
            }
        }
        _ => panic!("unsupported classifier input: {ty:?}"),
    };
    output.push(token);
}

fn tokens(ty: &Ty) -> Vec<String> {
    let mut result = Vec::new();
    describe(ty, &mut result);
    result
}

#[track_caller]
pub(super) fn fixed_shape_drop(ty: &Ty, cap: usize) -> Option<Vec<FieldDrop>> {
    let actual = super::fixed_shape_drop(ty, cap);
    if !fai_test_cases::enabled() {
        return actual;
    }
    let fields =
        actual.map(|slots| slots.iter().map(|slot| format!("{slot:?}")).collect::<Vec<_>>());
    fai_test_cases::classification("releaseFields", &tokens(ty), cap, fields).map(|values| {
        values
            .iter()
            .map(|slot| match slot.as_str() {
                "Immediate" => FieldDrop::Immediate,
                "Boxed" => FieldDrop::Boxed,
                "Dynamic" => FieldDrop::Dynamic,
                _ => panic!("unknown release class"),
            })
            .collect()
    })
}

#[track_caller]
pub(super) fn inline_aggregate_fields(ty: &Ty, cap: usize) -> Option<Vec<AggField>> {
    let actual = super::inline_aggregate_fields(ty, cap);
    if !fai_test_cases::enabled() {
        return actual;
    }
    let fields =
        actual.map(|slots| slots.iter().map(|slot| format!("{slot:?}")).collect::<Vec<_>>());
    fai_test_cases::classification("comparisonFields", &tokens(ty), cap, fields).map(|values| {
        values
            .iter()
            .map(|slot| match slot.as_str() {
                "Immediate" => AggField::Immediate,
                "Boxed" => AggField::Boxed,
                "Int" => AggField::Int,
                _ => panic!("unknown comparison class"),
            })
            .collect()
    })
}

#[track_caller]
pub(super) fn drop_class(ty: &Ty) -> DropPlan {
    let actual = super::drop_class(ty);
    if !fai_test_cases::enabled() {
        return actual;
    }
    let value = match actual {
        DropPlan::Leaf { tag_check } => (true, tag_check),
        DropPlan::Data { tag_check } => (false, tag_check),
        _ => panic!("unexpected array classification"),
    };
    match fai_test_cases::classification("arrayRelease", &tokens(ty), 0, value) {
        (true, tag_check) => DropPlan::Leaf { tag_check },
        (false, tag_check) => DropPlan::Data { tag_check },
    }
}
