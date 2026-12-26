//! An independent copy of an object's decoded members in traversal order.
//! The type stream records each value's role in its parent. The payload
//! stores unquoted names, decoded string data and exact number spellings.
//! No part references the input document.

use super::{ARRAY, ESCAPED, FALSE, NULL, NUMBER, Node, OBJECT, STRING, TRUE};

// One byte identifies both a token and its decoded length. The codes for
// each kind are consecutive, in length order. A long scalar continues
// with ordinary data entries, even across a UTF-8 boundary.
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
        let tag = kind as usize;
        let first = ALPHABET.first[tag];
        debug_assert!(bytes.len() < usize::from(ALPHABET.first[tag + 1] - first));
        self.metadata.push(first + bytes.len() as u8);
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
            // Controls precede quote and backslash in decoded byte order.
            self.metadata.push(special_code(byte));
            bytes = remaining;
        }
        self.part(end, &[]);
    }

    fn finish(self) -> Vec<u8> {
        if self.metadata.is_empty() {
            return Vec::new();
        }
        // Keep the little-endian count of logical (kind, argument) components
        // so the shorter encoding preserves structural ordering. Each input
        // byte accounts for at most one pair in a document below 2^29 bytes.
        let size = u32::try_from(2 * self.metadata.len()).expect("bounded member count");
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
struct Output {
    left: [u8; 8],
    right: [u8; 2],
    begin: u8,
    end: u8,
    count: u8,
    size: u8,
}

const fn layout(left: &[u8], count: u8, right: &[u8]) -> Output {
    assert!(left.len() + right.len() <= 6 && count <= 16 && right.len() <= 2);
    let begin = left.len() as u8;
    let end = begin + count;
    let size = end + right.len() as u8;
    let mut entry = Output { left: [0; 8], right: [0; 2], begin, end, count, size };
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

struct Alphabet {
    first: [u8; Kind::Special as usize + 1],
    output: [Output; 256],
}

// This table is shared by every document. Field copies contain only the
// codes and decoded payload. All JSON syntax comes from the encoder.
static ALPHABET: Alphabet = {
    // Kind, maximum payload length, left delimiter, right delimiter.
    let kinds: &[(Kind, u8, &[u8], &[u8])] = &[
        (Kind::Null, 0, b"null", b""),
        (Kind::False, 0, b"false", b""),
        (Kind::True, 0, b"true", b""),
        (Kind::Number, 16, b"", b""),
        (Kind::Text, 16, b"\"", b"\""),
        (Kind::Array, 0, b"[", b""),
        (Kind::Object, 0, b"{", b""),
        (Kind::NextNull, 0, b",null", b""),
        (Kind::NextFalse, 0, b",false", b""),
        (Kind::NextTrue, 0, b",true", b""),
        (Kind::NextNumber, 16, b",", b""),
        (Kind::NextText, 16, b",\"", b"\""),
        (Kind::NextArray, 0, b",[", b""),
        (Kind::NextObject, 0, b",{", b""),
        (Kind::FirstName, 16, b"\"", b"\":"),
        (Kind::Name, 16, b",\"", b"\":"),
        (Kind::EndArray, 0, b"]", b""),
        (Kind::EndObject, 0, b"}", b""),
        (Kind::StartText, 16, b"\"", b""),
        (Kind::StartNextText, 16, b",\"", b""),
        (Kind::EndText, 0, b"\"", b""),
        (Kind::StartFirstName, 16, b"\"", b""),
        (Kind::StartName, 16, b",\"", b""),
        (Kind::EndName, 0, b"\":", b""),
        (Kind::Data, 16, b"", b""),
    ];
    assert!(kinds.len() == Kind::Special as usize);
    let mut first = [0; Kind::Special as usize + 1];
    let mut output = [layout(b"", 0, b""); 256];
    let mut tag = 0;
    let mut code = 0;
    while tag < kinds.len() {
        let (kind, width, left, right) = kinds[tag];
        assert!(tag == kind as usize);
        first[tag] = code as u8;
        let mut n = 0;
        while n <= width {
            output[code] = layout(left, n, right);
            code += 1;
            n += 1;
        }
        tag += 1;
    }
    assert!(code + 34 <= output.len());
    first[Kind::Special as usize] = code as u8;
    let mut escape = 0;
    while escape < 34 {
        let byte = match escape {
            32 => b'"',
            33 => b'\\',
            other => other,
        };
        let (text, n) = super::escaped_byte(byte);
        let (visible, _) = text.split_at(n);
        output[code] = layout(visible, 0, b"");
        code += 1;
        escape += 1;
    }
    Alphabet { first, output }
};

fn special_code(byte: u8) -> u8 {
    let offset = match byte {
        0..=31 => byte,
        b'"' => 32,
        b'\\' => 33,
        _ => unreachable!("ordinary string byte"),
    };
    ALPHABET.first[Kind::Special as usize] + offset
}

pub(in super::super) fn write(bytes: &[u8], out: &mut Vec<u8>) {
    if bytes.is_empty() {
        return;
    }
    let (size, body) = bytes.split_first_chunk::<4>().expect("member header");
    let (codes, mut payload) = body.split_at(u32::from_le_bytes(*size) as usize / 2);
    // Each token fits a 24-byte write window, with at most six bytes
    // beyond its payload. The last group can use a tighter bound: the
    // payload includes 16 padding bytes, so eight more cover the window.
    for group in codes.chunks(256) {
        let start = out.len();
        let space = (24 * group.len()).min(payload.len() + 6 * group.len() + 8);
        out.resize(start + space, 0);
        let mut tail = &mut out[start..];
        for &code in group {
            let item = &ALPHABET.output[code as usize];
            let from = item.begin as usize;
            let end = item.end as usize;
            let target = tail.first_chunk_mut::<24>().expect("reserved token window");
            target[..8].copy_from_slice(&item.left);
            target[from..from + 16].copy_from_slice(&payload[..16]);
            target[end..end + 2].copy_from_slice(&item.right);
            payload = &payload[item.count as usize..];
            tail = &mut tail[item.size as usize..];
        }
        let unused = tail.len();
        out.truncate(out.len() - unused);
    }
    debug_assert_eq!(payload.len(), 16);
}
