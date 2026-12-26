//! An independent copy of an object's decoded members in traversal order.
//! The type stream records each value's role in its parent. The payload
//! stores unquoted names, decoded string data and exact number spellings.
//! No part references the input document.

use super::{ARRAY, ESCAPED, FALSE, NULL, NUMBER, Node, OBJECT, STRING, TRUE};

// Each two-byte entry identifies a value and a length of at most 16.
// Container boundaries, booleans and null carry no text. A long scalar
// continues with ordinary data entries, even across a UTF-8 boundary.
#[derive(Clone, Copy)]
#[repr(u8)]
enum Kind {
    Null,
    False,
    True,
    Number,
    Text,
    Array,
    Object,
    NextNull,
    NextFalse,
    NextTrue,
    NextNumber,
    NextText,
    NextArray,
    NextObject,
    FirstName,
    Name,
    EndArray,
    EndObject,
    StartText,
    StartNextText,
    EndText,
    StartFirstName,
    StartName,
    EndName,
    Data,
    Special,
}

#[derive(Default)]
struct Fields {
    metadata: Vec<u8>,
    payload: Vec<u8>,
}

impl Fields {
    fn part(&mut self, kind: Kind, bytes: &[u8]) {
        debug_assert!(bytes.len() <= 16);
        self.metadata.extend_from_slice(&[kind as u8, bytes.len() as u8]);
        self.payload.extend_from_slice(bytes);
    }

    fn string(&mut self, node: Node, text: &[u8], key: bool, more: bool) {
        let (complete, start, end) = match (key, more) {
            (false, false) => (Kind::Text, Kind::StartText, Kind::EndText),
            (false, true) => (Kind::NextText, Kind::StartNextText, Kind::EndText),
            (true, false) => (Kind::FirstName, Kind::StartFirstName, Kind::EndName),
            (true, true) => (Kind::Name, Kind::StartName, Kind::EndName),
        };
        let mut bytes = node.slice(text);
        if node.tag() == STRING && bytes.len() <= 16 {
            self.part(complete, bytes);
            return;
        }
        let mut first = start;
        while !bytes.is_empty() {
            let n = if node.tag() == ESCAPED { super::scan(bytes) } else { bytes.len() };
            let (run, rest) = bytes.split_at(n);
            for chunk in run.chunks(16) {
                self.part(first, chunk);
                first = Kind::Data;
            }
            let Some((&byte, remaining)) = rest.split_first() else { break };
            if !matches!(first, Kind::Data) {
                self.part(first, &[]);
                first = Kind::Data;
            }
            // Store the actual decoded ASCII byte. Escaping happens at output.
            self.metadata.extend_from_slice(&[Kind::Special as u8, byte]);
            bytes = remaining;
        }
        self.part(end, &[]);
    }

    fn finish(self) -> Vec<u8> {
        if self.metadata.is_empty() {
            return Vec::new();
        }
        // A document contains fewer than 2^29 bytes. Each input byte
        // accounts for at most one two-byte entry, including delimiters.
        let size = u32::try_from(self.metadata.len()).expect("bounded member count");
        let mut bytes = Vec::with_capacity(4 + self.metadata.len() + self.payload.len() + 16);
        bytes.extend_from_slice(&size.to_le_bytes());
        bytes.extend_from_slice(&self.metadata);
        bytes.extend_from_slice(&self.payload);
        // The encoder reads one initialized window even for the last field.
        bytes.extend_from_slice(&[0; 16]);
        bytes
    }
}

pub(in super::super) fn copy(nodes: &[Node], text: &[u8], root: Node) -> Vec<u8> {
    debug_assert_eq!(root.tag(), OBJECT);
    let mut fields = Fields::default();
    let mut open = vec![(root, 0)];
    while let Some((parent, at)) = open.last_mut() {
        let object = parent.tag() == OBJECT;
        let Some(&node) = parent.slice(nodes).get(*at) else {
            open.pop();
            if !open.is_empty() {
                fields.part(if object { Kind::EndObject } else { Kind::EndArray }, &[]);
            }
            continue;
        };
        let key = object && *at % 2 == 0;
        let more = *at != 0 && (!object || key);
        *at += 1;
        match node.tag() {
            NULL => fields.part(if more { Kind::NextNull } else { Kind::Null }, &[]),
            FALSE => fields.part(if more { Kind::NextFalse } else { Kind::False }, &[]),
            TRUE => fields.part(if more { Kind::NextTrue } else { Kind::True }, &[]),
            NUMBER => {
                let mut kind = if more { Kind::NextNumber } else { Kind::Number };
                for chunk in node.slice(text).chunks(16) {
                    fields.part(kind, chunk);
                    kind = Kind::Data;
                }
            }
            STRING | ESCAPED => fields.string(node, text, key, more),
            ARRAY | OBJECT => {
                let kind = match (node.tag() == OBJECT, more) {
                    (false, false) => Kind::Array,
                    (false, true) => Kind::NextArray,
                    (true, false) => Kind::Object,
                    (true, true) => Kind::NextObject,
                };
                fields.part(kind, &[]);
                open.push((node, 0));
            }
            _ => unreachable!("three-bit JSON tag"),
        }
    }
    fields.finish()
}

#[derive(Clone, Copy)]
#[repr(align(16))]
struct Syntax {
    left: [u8; 8],
    right: [u8; 2],
    before: u8,
    after: u8,
}

const fn delimit(left: &[u8], right: &[u8]) -> Syntax {
    let mut entry =
        Syntax { left: [0; 8], right: [0; 2], before: left.len() as u8, after: right.len() as u8 };
    let mut i = 0;
    while i < left.len() {
        entry.left[i] = left[i];
        i += 1;
    }
    i = 0;
    while i < right.len() {
        entry.right[i] = right[i];
        i += 1;
    }
    entry
}

const fn prefix(text: &[u8]) -> Syntax {
    delimit(text, b"")
}

// Every document uses the same syntax. Map each tag explicitly so the enum
// declaration and the encoder do not depend on the same ordering.
static SYNTAX: [Syntax; Kind::Special as usize] = {
    let mut table = [prefix(b""); Kind::Special as usize];
    table[Kind::Null as usize] = prefix(b"null");
    table[Kind::False as usize] = prefix(b"false");
    table[Kind::True as usize] = prefix(b"true");
    table[Kind::Text as usize] = delimit(b"\"", b"\"");
    table[Kind::Array as usize] = prefix(b"[");
    table[Kind::Object as usize] = prefix(b"{");
    table[Kind::NextNull as usize] = prefix(b",null");
    table[Kind::NextFalse as usize] = prefix(b",false");
    table[Kind::NextTrue as usize] = prefix(b",true");
    table[Kind::NextNumber as usize] = prefix(b",");
    table[Kind::NextText as usize] = delimit(b",\"", b"\"");
    table[Kind::NextArray as usize] = prefix(b",[");
    table[Kind::NextObject as usize] = prefix(b",{");
    table[Kind::FirstName as usize] = delimit(b"\"", b"\":");
    table[Kind::Name as usize] = delimit(b",\"", b"\":");
    table[Kind::EndArray as usize] = prefix(b"]");
    table[Kind::EndObject as usize] = prefix(b"}");
    table[Kind::StartText as usize] = prefix(b"\"");
    table[Kind::StartNextText as usize] = prefix(b",\"");
    table[Kind::EndText as usize] = prefix(b"\"");
    table[Kind::StartFirstName as usize] = prefix(b"\"");
    table[Kind::StartName as usize] = prefix(b",\"");
    table[Kind::EndName as usize] = prefix(b"\":");
    table
};

pub(in super::super) fn write(bytes: &[u8], out: &mut Vec<u8>) {
    if bytes.is_empty() {
        return;
    }
    let (size, body) = bytes.split_first_chunk::<4>().expect("member header");
    let (codes, mut payload) = body.split_at(u32::from_le_bytes(*size) as usize);
    // Limit the extra initialized space even for a very large collection.
    // Each token writes at most six prefix bytes, a 16-byte window and
    // a two-byte suffix. Only bytes in the true span survive truncation.
    for group in codes.as_chunks::<2>().0.chunks(256) {
        let start = out.len();
        out.resize(start + 24 * group.len(), 0);
        let mut tail = &mut out[start..];
        for &[tag, count] in group {
            if tag == Kind::Special as u8 {
                let (escape, n) = super::escaped_byte(count);
                tail[..n].copy_from_slice(&escape[..n]);
                tail = &mut tail[n..];
                continue;
            }
            let syntax = &SYNTAX[tag as usize];
            let from = syntax.before as usize;
            let end = from + count as usize;
            let target = tail.first_chunk_mut::<24>().expect("reserved token window");
            target[..8].copy_from_slice(&syntax.left);
            target[from..from + 16].copy_from_slice(&payload[..16]);
            target[end..end + 2].copy_from_slice(&syntax.right);
            payload = &payload[count as usize..];
            tail = &mut tail[end + syntax.after as usize..];
        }
        let unused = tail.len();
        out.truncate(out.len() - unused);
    }
    debug_assert_eq!(payload.len(), 16);
}
