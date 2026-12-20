//! Relocatable data and bounded native operations on literal bytes.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{InstBuilder, InstructionData, MemFlags, Opcode, Type, Value, types};
use cranelift_module::{DataDescription, DataId, Linkage, Module};
use fai_runtime as rt;

use super::{Translator, declare_descriptor_in_data, fits_immediate};

pub(super) struct Immortal {
    data: DataId,
    contents: Contents,
}

#[derive(Clone, Copy)]
enum Contents {
    Other,
    Text(ShortText),
    Int(i64),
    Words([u64; 4]),
}

#[derive(Clone, Copy)]
struct ShortText {
    bytes: [u8; 16],
    len: usize,
}

/// Native word representation shared by literal stores and comparisons.
pub(super) fn word(bytes: &[u8]) -> (Type, i64) {
    match bytes.len() {
        8 => (types::I64, i64::from_ne_bytes(bytes.try_into().expect("eight bytes"))),
        4 => (types::I32, i64::from(u32::from_ne_bytes(bytes.try_into().expect("four bytes")))),
        2 => (types::I16, i64::from(u16::from_ne_bytes(bytes.try_into().expect("two bytes")))),
        1 => (types::I8, i64::from(bytes[0])),
        _ => unreachable!("literal operation uses a native word width"),
    }
}

impl<M: Module> Translator<'_, M> {
    /// Borrow insertion may bind a literal to a local before the comparison.
    /// Remember its bytes on the emitted SSA value, never a rebindable variable.
    pub(super) fn record_short_text(&mut self, value: Value, bytes: &[u8]) {
        let mut text = ShortText { bytes: [0; 16], len: bytes.len() };
        if let Some(dest) = text.bytes.get_mut(..bytes.len()) {
            dest.copy_from_slice(bytes);
            self.immortal_values.get_mut(&value).expect("emitted literal").contents =
                Contents::Text(text);
        }
    }

    /// Compare two evaluated, borrowed Strings when one is a literal.
    pub(super) fn literal_string_eq(&mut self, left: Value, right: Value) -> Option<Value> {
        let short = |value| match self.immortal_values.get(&value)?.contents {
            Contents::Text(text) => Some(text),
            _ => None,
        };
        let (text, literal) =
            if let Some(literal) = short(left) { (right, literal) } else { (left, short(right)?) };
        let n = literal.len;
        let len = self.load_slot(text, rt::STRING_LEN_OFFSET / 8);
        let same_len = self.builder.ins().icmp_imm(IntCC::Equal, len, n as i64);
        if n == 0 {
            return Some(self.tag_bool(same_len));
        }
        let inspect = self.builder.create_block();
        let slice = self.builder.create_block();
        let compare = self.builder.create_block();
        let done = self.builder.create_block();
        let base = self.builder.append_block_param(compare, types::I64);
        let equal = self.builder.append_block_param(done, types::I8);
        self.builder.ins().brif(same_len, inspect, &[], done, &[same_len.into()]);

        self.builder.switch_to_block(inspect);
        self.builder.seal_block(inspect);
        let descriptor = self.load_slot(text, rt::DESC_OFFSET / 8);
        let kind = self.load_slot(descriptor, 0);
        let view = self.builder.ins().icmp_imm(IntCC::Equal, kind, rt::KIND_STRING_SLICE as i64);
        self.builder.ins().brif(view, slice, &[], compare, &[text.into()]);

        self.builder.set_cold_block(slice);
        self.builder.switch_to_block(slice);
        self.builder.seal_block(slice);
        let owner = self.builder.ins().load(
            types::I64,
            MemFlags::new(),
            text,
            rt::SLICE_BASE_OFFSET as i32,
        );
        let offset = self.builder.ins().load(
            types::I64,
            MemFlags::new(),
            text,
            rt::SLICE_OFFSET_OFFSET as i32,
        );
        let window = self.builder.ins().iadd(owner, offset);
        self.builder.ins().jump(compare, &[window.into()]);

        self.builder.switch_to_block(compare);
        self.builder.seal_block(compare);
        // The first and last words may overlap. Both are entirely inside
        // the verified window, with no alignment or padding requirement.
        let width = 1usize << n.min(8).ilog2();
        let mut matches = |start: usize| {
            let (ty, expected) = word(&literal.bytes[start..start + width]);
            let actual = self.builder.ins().load(
                ty,
                MemFlags::new(),
                base,
                (rt::STRING_BYTES_OFFSET + start) as i32,
            );
            let expected = self.builder.ins().iconst(ty, expected);
            self.builder.ins().icmp(IntCC::Equal, actual, expected)
        };
        let first = matches(0);
        let result = if n == width {
            first
        } else {
            let last = matches(n - width);
            self.builder.ins().band(first, last)
        };
        self.builder.ins().jump(done, &[result.into()]);
        self.builder.switch_to_block(done);
        self.builder.seal_block(done);
        Some(self.tag_bool(equal))
    }

    pub(super) fn immortal_address(&mut self, data: DataId) -> Value {
        let ptr = self.ptr();
        let gv = self.module.declare_data_in_func(data, self.builder.func);
        let value = self.builder.ins().symbol_value(ptr, gv);
        self.immortal_values.insert(value, Immortal { data, contents: Contents::Other });
        value
    }

    fn define_data(&mut self, kind: &str, mut desc: DataDescription, writable: bool) -> DataId {
        let name = format!("{}__fn{}__{kind}{}", self.base, self.fn_index, self.literal_counter);
        self.literal_counter += 1;
        let id = self.module.declare_data(&name, Linkage::Local, writable, false).expect("literal");
        desc.set_align(8);
        self.module.define_data(id, &desc).expect("define literal");
        id
    }

    pub(super) fn define_literal(&mut self, kind: &str, desc: DataDescription) -> Value {
        let id = self.define_data(kind, desc, true);
        self.immortal_address(id)
    }

    // A lookup table is read-only native data. Its address must never enter
    // the map of Fai object pointers or acquire a reference count.
    fn byte_class_address(&mut self, words: [u64; 4]) -> Value {
        let mut desc = DataDescription::new();
        desc.define(Box::new(rt::byte_class_table(words)));
        let id = self.define_data("byte_class", desc, false);
        let gv = self.module.declare_data_in_func(id, self.builder.func);
        let ptr = self.ptr();
        self.builder.ins().symbol_value(ptr, gv)
    }

    pub(super) fn raw_byte_class(&mut self, values: &[Value]) -> Option<Value> {
        let [a, b, c, d] = values else { return None };
        let word = |v| self.constant_int(v).map(|n| n as u64);
        let words = [word(*a)?, word(*b)?, word(*c)?, word(*d)?];
        Some(self.byte_class_address(words))
    }

    pub(super) fn boxed_byte_class(&mut self, class: Value) -> Option<Value> {
        let Contents::Words(words) = self.immortal_values.get(&class)?.contents else {
            return None;
        };
        Some(self.byte_class_address(words))
    }

    fn constant_word(&self, v: Value) -> Option<i64> {
        let dfg = &self.builder.func.dfg;
        let inst = dfg.value_def(dfg.resolve_aliases(v)).inst()?;
        match dfg.insts[inst] {
            InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Some(imm.bits()),
            _ => None,
        }
    }

    fn constant_int(&self, raw: Value) -> Option<i64> {
        if let Some(n) = self.constant_word(raw) {
            return Some(n);
        }
        // Source negation lowers to wrapping subtraction from zero.
        let dfg = &self.builder.func.dfg;
        let inst = dfg.value_def(dfg.resolve_aliases(raw)).inst()?;
        let InstructionData::Binary { opcode: Opcode::Isub, args: [left, right] } = dfg.insts[inst]
        else {
            return None;
        };
        if self.constant_word(left)? != 0 {
            return None;
        }
        Some(self.constant_word(right)?.wrapping_neg())
    }

    /// Convert a raw constant to the same uniform word as `fai_box_int`.
    /// The tagged form is itself a constant; a wider Int gets an immortal box.
    pub(super) fn literal_int_slot(&mut self, raw: Value) -> Option<Value> {
        let n = self.constant_int(raw)?;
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
        let value = self.define_literal("int", desc);
        self.immortal_values.get_mut(&value).expect("emitted literal").contents = Contents::Int(n);
        Some(value)
    }

    fn int_word(&self, value: Value) -> Option<u64> {
        if let Some(tagged) = self.constant_word(value) {
            return (tagged & 1 == 1).then_some((tagged >> 1) as u64);
        }
        match self.immortal_values.get(&value)?.contents {
            Contents::Int(n) => Some(n as u64),
            _ => None,
        }
    }

    /// Every evaluated uniform slot must be a tagged immediate or a
    /// relocation to other permanent data.
    fn static_slots(&self, fields: &[Value]) -> bool {
        fields.iter().all(|v| {
            self.immortal_values.contains_key(v)
                || self.constant_word(*v).is_some_and(|n| n & 1 == 1)
        })
    }

    fn literal_slots(&mut self, mut bytes: Vec<u8>, fields: &[Value]) -> DataDescription {
        let start = bytes.len();
        for &v in fields {
            bytes.extend_from_slice(&self.constant_word(v).unwrap_or(0).to_le_bytes());
        }
        let mut desc = DataDescription::new();
        desc.define(bytes.into_boxed_slice());
        for (index, v) in fields.iter().enumerate() {
            if let Some(target) = self.immortal_values.get(v) {
                let gv = self.module.declare_data_in_data(target.data, &mut desc);
                desc.write_data_addr((start + index * 8) as u32, gv, 0);
            }
        }
        desc
    }

    /// The ordinary list-backed text table owns a list and a storage marker.
    /// A permanent list already owns only permanent tuples and strings.
    pub(super) fn literal_text_pairs(&mut self, source: Value) -> Option<Value> {
        if !self.static_slots(&[source]) {
            return None;
        }
        let size = rt::HEADER_SIZE + 16;
        let mut header = vec![0; rt::HEADER_SIZE];
        header[rt::RC_OFFSET..rt::RC_OFFSET + 8].copy_from_slice(&rt::IMMORTAL_RC.to_le_bytes());
        header[rt::SIZE_OFFSET..rt::SIZE_OFFSET + 8].copy_from_slice(&(size as u64).to_le_bytes());
        let marker = self.builder.ins().iconst(types::I64, rt::TEXT_PAIRS_LIST_MARKER);
        let mut desc = self.literal_slots(header, &[source, marker]);
        let descriptor = declare_descriptor_in_data(self.module, &mut desc, "FAI_TEXT_PAIRS_DESC");
        desc.write_data_addr(rt::DESC_OFFSET as u32, descriptor, 0);
        Some(self.define_literal("pairs", desc))
    }

    /// Retain the ordinary partial-application layout, including its reference
    /// to the closure's uniform entry. The prefix can be extended, passed
    /// between tasks and applied repeatedly without an owning heap cell.
    pub(super) fn literal_pap(&mut self, callee: Value, args: &[Value]) -> Option<Value> {
        if !(1..=8).contains(&args.len()) || !self.static_slots(args) {
            return None;
        }
        let target = self.immortal_values.get(&callee)?.data;
        let size = rt::PAP_ARGS_OFFSET + args.len() * 8;
        let mut bytes = Vec::with_capacity(size);
        bytes.resize(rt::PAP_ARGS_OFFSET, 0);
        bytes[rt::RC_OFFSET..rt::RC_OFFSET + 8].copy_from_slice(&rt::IMMORTAL_RC.to_le_bytes());
        bytes[rt::SIZE_OFFSET..rt::SIZE_OFFSET + 8].copy_from_slice(&(size as u64).to_le_bytes());
        bytes[rt::PAP_NARGS_OFFSET..rt::PAP_NARGS_OFFSET + 8]
            .copy_from_slice(&(args.len() as u64).to_le_bytes());
        let mut desc = self.literal_slots(bytes, args);
        let descriptor = declare_descriptor_in_data(self.module, &mut desc, "FAI_PAP_DESC");
        desc.write_data_addr(rt::DESC_OFFSET as u32, descriptor, 0);
        let function = self.module.declare_data_in_data(target, &mut desc);
        desc.write_data_addr(rt::PAP_FUNC_OFFSET as u32, function, 0);
        Some(self.define_literal("pap", desc))
    }

    /// A computed pointer, including a control-flow merge, stays dynamic.
    pub(super) fn literal_cell(&mut self, tag: u32, fields: &[Value]) -> Option<Value> {
        let header = rt::compact_data_metadata(tag, fields.len(), 0)? | rt::IMMORTAL_RC;
        if !self.static_slots(fields) {
            return None;
        }
        let mut bytes = Vec::with_capacity(rt::COMPACT_FIELDS_OFFSET + 8 * fields.len());
        bytes.extend_from_slice(&header.to_le_bytes());
        let desc = self.literal_slots(bytes, fields);
        let value = self.define_literal("cell", desc);
        // Preserve the literal tuple itself for any other uses. Only a typed
        // span operation can interpret these four slots as class words.
        if let [a, b, c, d] = fields
            && let [Some(a), Some(b), Some(c), Some(d)] =
                [*a, *b, *c, *d].map(|field| self.int_word(field))
        {
            self.immortal_values.get_mut(&value).expect("emitted literal").contents =
                Contents::Words([a, b, c, d]);
        }
        Some(value)
    }
}
