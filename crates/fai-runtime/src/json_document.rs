//! Typed bridge for the standard library's immutable JSON documents.
//!
//! The two backing buffers are ordinary Fai arrays and bytes. All parsing
//! temporaries die before publication. Rendering borrows a root graph for
//! one non-suspending call and gives the caller a fresh byte buffer.

mod index;
#[cfg(test)]
mod tests;

use crate::{Value, fai_data_peek, fai_data_tag, imm_int};
use index::Node;

fn data(tag: i64, fields: &[Value]) -> Value {
    // SAFETY: every field transfers an owned reference or an immediate.
    unsafe { crate::fai_make_data(tag, fields.len() as i64, fields.as_ptr()) }
}

/// Decode an immutable UTF-8 buffer. Only the depth argument is consumed.
#[unsafe(no_mangle)]
pub extern "C" fn fai_json_document_parse_borrowed(input: Value, depth: Value) -> Value {
    let limit = crate::unbox_int(depth);
    crate::fai_drop(depth);
    // SAFETY: the caller holds a live Bytes for this entire read.
    let input = unsafe { crate::bytes_bytes(input) };
    match index::parse(input, limit) {
        Err((offset, message)) => {
            let error = data(0, &[imm_int(offset as i64), crate::make_string(message.as_bytes())]);
            data(1, &[error])
        }
        Ok(doc) => {
            let len = doc.nodes.len();
            let array = crate::alloc_array(len, len);
            // SAFETY: the exclusive array has exactly `len` slots. Node
            // is a transparent tagged Int; none of these words owns a cell.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    doc.nodes.as_ptr(),
                    array.add(crate::ARRAY_ELEMS_OFFSET).cast::<Node>(),
                    len,
                );
            }
            let value = data(0, &[crate::from_obj(array), crate::make_bytes(&doc.text)]);
            data(0, &[value])
        }
    }
}

fn slots(array: &Value) -> &[Value] {
    // SAFETY: the enclosing typed call keeps this ordinary, uniform-slot
    // array alive. No array in the document or output type holds raw Floats.
    unsafe {
        std::slice::from_raw_parts(
            crate::as_obj(*array).add(crate::ARRAY_ELEMS_OFFSET).cast(),
            crate::array_len(*array),
        )
    }
}

fn nodes(array: &Value) -> &[Node] {
    let words = slots(array);
    // SAFETY: Node is repr(transparent) over Value; the opaque index holds
    // only parser-authored tokens, including after a checked permutation.
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), words.len()) }
}

/// Check decoded names in every object of a borrowed index.
#[unsafe(no_mangle)]
pub extern "C" fn fai_json_document_unique_borrowed(array: Value, bytes: Value) -> Value {
    // SAFETY: both words belong to the same immutable Document.
    crate::from_bool(index::unique(nodes(&array), unsafe { crate::bytes_bytes(bytes) }))
}

fn field(value: Value, position: i64) -> Value {
    fai_data_peek(value, imm_int(position))
}

/// Copy a borrowed object view into independent decoded member storage.
#[unsafe(no_mangle)]
pub extern "C" fn fai_json_document_copy_members_borrowed(view: Value) -> Value {
    let array = field(view, 0);
    // SAFETY: the typed view retains both the token array and the decoded text.
    let text = unsafe { crate::bytes_bytes(field(view, 1)) };
    let root = Node(field(view, 2));
    crate::make_bytes(&index::detached::copy(nodes(&array), text, root))
}

fn string(output: &mut Vec<u8>, text: Value) {
    output.push(b'"');
    // SAFETY: all callers pass a String field of a live value or member.
    index::escape(output, unsafe { crate::string_bytes(text) });
    output.push(b'"');
}

fn append_view(output: &mut Vec<u8>, view: Value, fields_only: bool) {
    let array = field(view, 0);
    let bytes = field(view, 1);
    let root = Node(field(view, 2));
    // SAFETY: At carries the originating document's owned Bytes and Array Int.
    let text = unsafe { crate::bytes_bytes(bytes) };
    if fields_only {
        index::members(nodes(&array), text, root, output);
    } else {
        index::write(nodes(&array), text, root, output);
    }
}

fn append_members(out: &mut Vec<u8>, members: Value, started: &mut bool) {
    let input = field(members, 0);
    if fai_data_tag(members) == imm_int(0) {
        if Node(field(input, 2)).len() == 0 {
            return;
        }
        if *started {
            out.push(b',');
        }
        append_view(out, input, true);
    } else {
        // SAFETY: Detached holds a live Bytes produced by copyMembers.
        let bytes = unsafe { crate::bytes_bytes(input) };
        if bytes.is_empty() {
            return;
        }
        if *started {
            out.push(b',');
        }
        index::detached::write(bytes, out);
    }
    *started = true;
}

struct Frame {
    object: bool,
    array: Value,
    position: usize,
    started: bool,
}

// Each entry borrows the typed arrays under the saved output root. Project
// the column metadata once; defer reading the actual slots until their row.
struct Column {
    tag: i64,
    key: Value,
    items: Value,
}

struct Rows {
    columns: Vec<Column>,
    length: usize,
    row: usize,
    index: usize,
    started: bool,
}

impl Rows {
    fn new(checked: Value) -> Self {
        let length = crate::unbox_int(field(checked, 0)) as usize;
        let columns = slots(&field(checked, 1))
            .iter()
            .map(|&col| {
                let tag = fai_data_tag(col) >> 1;
                let key = if tag == 0 { crate::FAI_UNIT } else { field(col, 0) };
                let items = field(col, i64::from(tag != 0));
                debug_assert!(slots(&items).len() >= length);
                Column { tag, key, items }
            })
            .collect();
        Self { columns, length, row: 0, index: 0, started: false }
    }

    // Return a nested value for the outer encoder to traverse. The cursor
    // already points past that field, even when it was last in its row.
    fn next(&mut self, out: &mut Vec<u8>) -> Option<Value> {
        while self.row < self.length {
            if self.index == 0 {
                if self.row > 0 {
                    out.push(b',');
                }
                out.push(b'{');
                self.started = false;
            }
            while let Some(col) = self.columns.get(self.index) {
                self.index += 1;
                let item = slots(&col.items)[self.row];
                if col.tag == 0 {
                    append_members(out, item, &mut self.started);
                    continue;
                }
                if self.started {
                    out.push(b',');
                }
                self.started = true;
                string(out, col.key);
                out.push(b':');
                match col.tag {
                    1 => out.extend_from_slice(crate::decimal_bytes(
                        crate::unbox_int(item),
                        &mut [0; 20],
                    )),
                    2 => string(out, item),
                    3 => out.extend_from_slice(if item == imm_int(0) { b"false" } else { b"true" }),
                    4 => return Some(item),
                    _ => unreachable!("typed JsonDocument.Column"),
                }
            }
            out.push(b'}');
            self.row += 1;
            self.index = 0;
        }
        None
    }
}

enum Pending {
    Group(Frame),
    Table(Rows),
}

// The two stacks are independent. An embedded view is always a complete
// subtree and returns before the next constructed field or element.
fn encode(root: Value) -> Vec<u8> {
    let mut output = Vec::new();
    let mut pending = Vec::new();
    let mut current = root;
    loop {
        // Constructor order and fields follow JsonDocument.Value. Every
        // projection borrows from `root` through this non-suspending call.
        match fai_data_tag(current) >> 1 {
            0 => output.extend_from_slice(b"null"),
            1 => output.extend_from_slice(if field(current, 0) == imm_int(0) {
                b"false"
            } else {
                b"true"
            }),
            2 => {
                let mut digits = [0; 20];
                let n = crate::unbox_int(field(current, 0));
                output.extend_from_slice(crate::decimal_bytes(n, &mut digits));
            }
            3 => string(&mut output, field(current, 0)),
            tag @ (4 | 5) => {
                let object = tag == 5;
                output.push(if object { b'{' } else { b'[' });
                pending.push(Pending::Group(Frame {
                    object,
                    array: field(current, 0),
                    position: 0,
                    started: false,
                }));
            }
            6 => append_view(&mut output, field(current, 0), false),
            7 => {
                output.push(b'[');
                pending.push(Pending::Table(Rows::new(field(current, 0))));
            }
            _ => unreachable!("typed JsonDocument.Value"),
        }
        loop {
            let frame = match pending.last_mut() {
                None => return output,
                Some(Pending::Group(frame)) => frame,
                Some(Pending::Table(rows)) => {
                    if let Some(item) = rows.next(&mut output) {
                        current = item;
                        break;
                    }
                    output.push(b']');
                    pending.pop();
                    continue;
                }
            };
            let Some(&child) = slots(&frame.array).get(frame.position) else {
                output.push(if frame.object { b'}' } else { b']' });
                pending.pop();
                continue;
            };
            frame.position += 1;
            if frame.object && fai_data_tag(child) == imm_int(1) {
                append_members(&mut output, field(child, 0), &mut frame.started);
                continue;
            }
            if frame.started {
                output.push(b',');
            }
            frame.started = true;
            if frame.object {
                string(&mut output, field(child, 0));
                output.push(b':');
                current = field(child, 1);
            } else {
                current = child;
            }
            break;
        }
    }
}

/// Serialize a borrowed JsonDocument.Value including all its embedded views.
#[unsafe(no_mangle)]
pub extern "C" fn fai_json_document_encode_borrowed(root: Value) -> Value {
    crate::make_bytes(&encode(root))
}
