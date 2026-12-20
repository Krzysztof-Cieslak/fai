//! Frame storage for short formatted integers consumed by a single reader.

use cranelift_codegen::ir::{InstBuilder, StackSlotData, StackSlotKind, types};
use cranelift_module::Module;
use fai_core::ir::{CExpr, ExprKind as K, Lit, Prim};
use fai_resolve::LocalId;
use fai_runtime as rt;
use fai_types::{Con, Ty};

use super::Translator;

/// Borrowing alone is insufficient: a split or substring can retain its input.
/// These readers return scalars or independently owned results. The two row
/// encoders copy all text, including the delimiters, into their output.
fn reads_once(op: Prim, args: &[CExpr], local: LocalId) -> bool {
    if !matches!(
        op,
        Prim::StringLength
            | Prim::StringContains
            | Prim::StringFind
            | Prim::BytesFindUtf8
            | Prim::TextPairsRenderList
            | Prim::TextPairsRenderRows
            | Prim::Eq
            | Prim::Compare
            | Prim::Hash
    ) || args.len() != op.arity()
    {
        return false;
    }
    let mut read = false;
    for (i, arg) in args.iter().enumerate() {
        match arg.kind {
            K::Local(id) if id == local => {
                if read || arg.ty != Ty::Con(Con::String) || !op.borrows_argument(i, &args[0].ty) {
                    return false;
                }
                read = true;
            }
            K::Local(_) | K::Lit(_) => {}
            _ => return false,
        }
    }
    read
}

/// Inspect only the straight-line prefix through the local's final drop.
/// Borrow insertion can put the reader and its cleanup inside a let RHS.
/// Literal operands may precede it; no alias, call, branch, or other format
/// may intervene. Thus the frame's slot is free before another use or loop.
fn confined(mut e: &CExpr, text: LocalId) -> bool {
    for _ in 0..16 {
        let K::Let { value, body, .. } = &e.kind else { return false };
        match &value.kind {
            K::Lit(_) => e = body,
            K::Let { .. } => e = value,
            K::Prim { op, args } if reads_once(*op, args, text) => {
                e = body;
                for _ in 0..8 {
                    let K::Drop { local, body } = &e.kind else { return false };
                    if *local == text {
                        return true;
                    }
                    e = body;
                }
                return false;
            }
            _ => return false,
        }
    }
    false
}

impl<M: Module> Translator<'_, M> {
    pub(super) fn temporary_decimal<'b>(&mut self, e: &'b CExpr) -> Option<&'b CExpr> {
        let K::Let { local, value, body } = &e.kind else { return None };
        let (format, duplicate) = match &value.kind {
            K::Dup { local, body } => (body, Some(*local)),
            _ => (value, None),
        };
        let K::Prim { op, args } = &format.kind else { return None };
        let (prefix, number, suffix) = match (op, args.as_slice()) {
            (Prim::IntToString, [n]) => (&[][..], n, &[][..]),
            (Prim::StrAppendInt, [left, n, right]) => {
                let (K::Lit(Lit::Str(a)), K::Lit(Lit::Str(b))) = (&left.kind, &right.kind) else {
                    return None;
                };
                if a.len() + b.len() > rt::DECIMAL_LITERAL_BYTES {
                    return None;
                }
                (a.as_slice(), n, b.as_slice())
            }
            _ => return None,
        };
        if !matches!(number.kind, K::Local(_) | K::Lit(Lit::Int(_))) || !confined(body, *local) {
            return None;
        }
        if let Some(owner) = duplicate {
            if !matches!(number.kind, K::Local(id) if id == owner) {
                return None;
            }
            // A later use retains its own reference. Converting this copy
            // to a raw integer can consume a full-width box.
            self.dup_local(owner);
        }
        let slot = *self.decimal_slot.get_or_insert_with(|| {
            self.builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                rt::DECIMAL_SLOT_BYTES as u32,
                3,
            ))
        });
        let address = self.builder.ins().stack_addr(types::I64, slot, 0);
        let left = self.string_literal(prefix);
        let n = self.expr(number);
        let raw = self.as_raw_int(n);
        let right = if prefix == suffix { left } else { self.string_literal(suffix) };
        let format = self.runtime("fai_format_int_in_slot", 4, false);
        self.builder.ins().call(format, &[address, left, raw, right]);
        self.define_var(*local, address);
        self.bce_transfer(*local, value);
        Some(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(i: usize) -> CExpr {
        CExpr::new(K::Local(LocalId::from_index(i)), Ty::Con(Con::String))
    }

    #[test]
    fn a_borrowing_reader_that_may_create_a_view_is_excluded() {
        assert!(!reads_once(Prim::StringSplit, &[text(1), text(0)], LocalId::from_index(0)));
    }

    #[test]
    fn a_reader_of_two_aliases_does_not_qualify() {
        assert!(!reads_once(Prim::Eq, &[text(0), text(0)], LocalId::from_index(0)));
    }

    #[test]
    fn an_encoder_can_copy_a_temporary_suffix() {
        let list = CExpr::new(K::Local(LocalId::from_index(4)), Ty::Error);
        assert!(reads_once(
            Prim::TextPairsRenderList,
            &[text(0), text(1), text(2), text(3), list],
            LocalId::from_index(3)
        ));
    }

    #[test]
    fn a_borrow_without_a_final_release_stays_ordinary() {
        let reader = CExpr::new(K::Prim { op: Prim::StringLength, args: vec![text(0)] }, Ty::int());
        let body = CExpr::new(
            K::Let {
                local: LocalId::from_index(1),
                value: Box::new(reader),
                body: Box::new(text(0)),
            },
            Ty::Con(Con::String),
        );
        assert!(!confined(&body, LocalId::from_index(0)));
    }
}
