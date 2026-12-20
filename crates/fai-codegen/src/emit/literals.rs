//! Relocatable data whose entire value graph is known to outlive the program.

use cranelift_codegen::ir::{InstBuilder, InstructionData, Opcode, Value, types};
use cranelift_module::{DataDescription, DataId, Linkage, Module};
use fai_runtime as rt;

use super::{Translator, declare_descriptor_in_data, fits_immediate};

impl<M: Module> Translator<'_, M> {
    pub(super) fn immortal_address(&mut self, data: DataId) -> Value {
        let ptr = self.ptr();
        let gv = self.module.declare_data_in_func(data, self.builder.func);
        let value = self.builder.ins().symbol_value(ptr, gv);
        self.immortal_values.insert(value, data);
        value
    }

    pub(super) fn define_literal(&mut self, kind: &str, mut desc: DataDescription) -> Value {
        let name = format!("{}__fn{}__{kind}{}", self.base, self.fn_index, self.literal_counter);
        self.literal_counter += 1;
        let id = self.module.declare_data(&name, Linkage::Local, true, false).expect("literal");
        desc.set_align(8);
        self.module.define_data(id, &desc).expect("define literal");
        self.immortal_address(id)
    }

    fn constant_word(&self, v: Value) -> Option<i64> {
        let dfg = &self.builder.func.dfg;
        let inst = dfg.value_def(dfg.resolve_aliases(v)).inst()?;
        match dfg.insts[inst] {
            InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Some(imm.bits()),
            _ => None,
        }
    }

    /// Convert a raw constant to the same uniform word as `fai_box_int`.
    /// The tagged form is itself a constant; a wider Int gets an immortal box.
    pub(super) fn literal_int_slot(&mut self, raw: Value) -> Option<Value> {
        let n = if let Some(n) = self.constant_word(raw) {
            n
        } else {
            // Source negation lowers to wrapping subtraction from zero.
            let dfg = &self.builder.func.dfg;
            let inst = dfg.value_def(dfg.resolve_aliases(raw)).inst()?;
            let InstructionData::Binary { opcode: Opcode::Isub, args: [left, right] } =
                dfg.insts[inst]
            else {
                return None;
            };
            if self.constant_word(left)? != 0 {
                return None;
            }
            self.constant_word(right)?.wrapping_neg()
        };
        if fits_immediate(n) {
            return Some(self.builder.ins().iconst(types::I64, (n << 1) | 1));
        }
        let size = rt::INT_VALUE_OFFSET + 8;
        let mut data = vec![0; size];
        data[rt::RC_OFFSET..rt::RC_OFFSET + 8].copy_from_slice(&rt::IMMORTAL_RC.to_le_bytes());
        data[rt::SIZE_OFFSET..rt::SIZE_OFFSET + 8].copy_from_slice(&(size as u64).to_le_bytes());
        data[rt::INT_VALUE_OFFSET..].copy_from_slice(&n.to_le_bytes());
        let mut desc = DataDescription::new();
        desc.define(data.into_boxed_slice());
        let descriptor = declare_descriptor_in_data(self.module, &mut desc, "FAI_INT_DESC");
        desc.write_data_addr(rt::DESC_OFFSET as u32, descriptor, 0);
        Some(self.define_literal("int", desc))
    }

    /// All fields have already run and crossed the uniform slot boundary.
    /// Embed only tagged immediates and relocations to other permanent data.
    /// A computed pointer, including a control-flow merge, stays dynamic.
    pub(super) fn literal_cell(&mut self, tag: u32, fields: &[Value]) -> Option<Value> {
        let header = rt::compact_data_metadata(tag, fields.len(), 0)? | rt::IMMORTAL_RC;
        if !fields.iter().all(|v| {
            self.immortal_values.contains_key(v)
                || self.constant_word(*v).is_some_and(|n| n & 1 == 1)
        }) {
            return None;
        }
        let mut bytes = Vec::with_capacity(rt::COMPACT_FIELDS_OFFSET + 8 * fields.len());
        bytes.extend_from_slice(&header.to_le_bytes());
        for &v in fields {
            bytes.extend_from_slice(&self.constant_word(v).unwrap_or(0).to_le_bytes());
        }
        let mut desc = DataDescription::new();
        desc.define(bytes.into_boxed_slice());
        for (index, v) in fields.iter().enumerate() {
            if let Some(&target) = self.immortal_values.get(v) {
                let gv = self.module.declare_data_in_data(target, &mut desc);
                desc.write_data_addr((rt::COMPACT_FIELDS_OFFSET + index * 8) as u32, gv, 0);
            }
        }
        Some(self.define_literal("cell", desc))
    }
}
