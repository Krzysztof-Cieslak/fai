//! Packed, owned JSON values. Each container's children occupy one contiguous
//! range before the parent. Object keys alternate with values. String and
//! number offsets refer to a separate, decoded UTF-8 buffer.

use std::collections::HashSet;

pub(super) mod detached;
#[cfg(test)]
mod tests;

const NULL: u64 = 0;
const FALSE: u64 = 1;
const TRUE: u64 = 2;
const NUMBER: u64 = 3;
const STRING: u64 = 4;
const ESCAPED: u64 = 5;
const ARRAY: u64 = 6;
const OBJECT: u64 = 7;
pub(super) const LIMIT: usize = (1 << 29) - 1;

// Each token is already a tagged, nonnegative Fai Int. The low three
// payload bits hold the tag, the following 29 bits the start and the next
// 29 the length. Both offsets and counts are bounded by the input length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub(super) struct Node(pub(super) i64);

impl Node {
    #[inline]
    fn new(tag: u64, start: usize, len: usize) -> Self {
        debug_assert!(start <= LIMIT && len <= LIMIT);
        Self(((len as u64) << 33 | (start as u64) << 4 | tag << 1 | 1) as i64)
    }

    #[inline]
    pub(super) fn tag(self) -> u64 {
        (self.0 as u64 >> 1) & 7
    }

    #[inline]
    pub(super) fn start(self) -> usize {
        (self.0 as usize >> 4) & LIMIT
    }

    #[inline]
    pub(super) fn len(self) -> usize {
        self.0 as usize >> 33
    }

    #[inline]
    fn slice<T>(self, data: &[T]) -> &[T] {
        &data[self.start()..self.start() + self.len()]
    }
}

pub(super) struct Document {
    pub(super) nodes: Vec<Node>,
    pub(super) text: Vec<u8>,
}

pub(super) type Error = (usize, &'static str);

struct Reader<'a> {
    input: &'a [u8],
    at: usize,
    text: Vec<u8>,
    nodes: Vec<Node>,
    pending: Vec<Node>,
}

struct Frame {
    kind: u64,
    first: usize,
}

#[inline]
fn special(byte: u8) -> bool {
    byte == b'"' || byte == b'\\' || byte < 0x20
}

#[inline]
fn scan(bytes: &[u8]) -> usize {
    let mut i = 0;
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    while let Some(window) = bytes[i..].first_chunk::<16>() {
        use std::arch::x86_64::*;
        // SAFETY: SSE2 is baseline on x86-64. The unaligned load stays
        // entirely inside a complete 16-byte input window.
        let mask = unsafe {
            let v = _mm_loadu_si128(window.as_ptr().cast());
            let low = _mm_set1_epi8(31);
            let control = _mm_cmpeq_epi8(_mm_min_epu8(v, low), v);
            let quote = _mm_cmpeq_epi8(v, _mm_set1_epi8(34));
            let slash = _mm_cmpeq_epi8(v, _mm_set1_epi8(92));
            _mm_movemask_epi8(_mm_or_si128(control, _mm_or_si128(quote, slash)))
        };
        if mask != 0 {
            return i + mask.trailing_zeros() as usize;
        }
        i += 16;
    }
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let zero = |v: u64| v.wrapping_sub(ONES) & !v;
    while let Some(window) = bytes[i..].first_chunk::<8>() {
        let word = u64::from_le_bytes(*window);
        let mask = zero(word ^ (ONES * 34))
            | zero(word ^ (ONES * 92))
            | (word.wrapping_sub(ONES * 32) & !word);
        if mask & HIGH != 0 {
            // A borrow can only set extra high bits *after* the first
            // matching byte. The first high bit is therefore exact.
            return i + (mask & HIGH).trailing_zeros() as usize / 8;
        }
        i += 8;
    }
    while i < bytes.len() && !special(bytes[i]) {
        i += 1;
    }
    i
}

#[inline]
fn append_prefix(output: &mut Vec<u8>, rest: &[u8], count: usize) {
    // For short tokens, one fixed-width copy avoids dispatching a tiny
    // variable-size memcpy. The whole input window is initialized and
    // only the requested prefix contributes to the logical length.
    debug_assert!(count <= rest.len());
    if count <= 16 && rest.len() >= 16 {
        let end = output.len() + count;
        output.extend_from_slice(&rest[..16]);
        output.truncate(end);
    } else {
        output.extend_from_slice(&rest[..count]);
    }
}

// The common literal check compares the whole fixed string. Only a rejected
// literal needs to locate the first mismatching byte or the end of input.
#[cold]
fn literal_error(rest: &[u8], expected: &[u8], start: usize) -> Error {
    let count = rest.iter().zip(expected).take_while(|(a, b)| a == b).count();
    (start + count, "invalid JSON literal")
}

impl Reader<'_> {
    #[inline]
    fn current(&self) -> u8 {
        self.input.get(self.at).copied().unwrap_or(0)
    }

    #[inline]
    fn skip_space(&mut self) -> u8 {
        while matches!(self.current(), b' ' | b'\n' | b'\r' | b'\t') {
            self.at += 1;
        }
        self.current()
    }

    #[inline]
    fn hex(&mut self) -> Result<u32, Error> {
        const DIGIT: [u8; 256] = {
            let mut table = [255; 256];
            let mut n = 0;
            while n < 10 {
                table[b'0' as usize + n] = n as u8;
                n += 1;
            }
            while n < 16 {
                table[b'a' as usize + n - 10] = n as u8;
                table[b'A' as usize + n - 10] = n as u8;
                n += 1;
            }
            table
        };
        let rest = &self.input[self.at..];
        if let Some(part) = rest.first_chunk::<4>() {
            let [a, b, c, d] = part.map(|x| u32::from(DIGIT[x as usize]));
            if a | b | c | d < 16 {
                self.at += 4;
                return Ok(a << 12 | b << 8 | c << 4 | d);
            }
        }
        // A missing or invalid digit ends this prefix before the fourth byte.
        let before = rest.iter().take_while(|&&b| b.is_ascii_hexdigit()).count();
        Err((self.at + before, "expected hexadecimal escape digit"))
    }

    fn escape(&mut self) -> Result<char, Error> {
        let c = self.current();
        self.at += 1;
        Ok(match c {
            b'"' | b'/' | b'\\' => c as char,
            b'b' => '\x08',
            b'f' => '\x0c',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                let hi = self.hex()?;
                let scalar = if (0xd800..=0xdbff).contains(&hi) {
                    if !self.input[self.at..].starts_with(b"\\u") {
                        return Err((self.at, "expected low-surrogate escape"));
                    }
                    self.at += 2;
                    let lo = self.hex()?;
                    if !(0xdc00..=0xdfff).contains(&lo) {
                        return Err((self.at - 4, "expected low surrogate"));
                    }
                    0x10000 + (hi - 0xd800) * 1024 + (lo - 0xdc00)
                } else {
                    hi
                };
                char::from_u32(scalar).ok_or((self.at - 4, "unpaired low surrogate"))?
            }
            _ => return Err((self.at - 1, "invalid string escape")),
        })
    }

    // Source and destination are disjoint. Even an unescaped name or
    // number is copied into the document before the caller drops its input.
    #[inline(always)]
    fn string(&mut self) -> Result<Node, Error> {
        self.at += 1;
        let start = self.text.len();
        let rest = &self.input[self.at..];
        let n = scan(rest);
        append_prefix(&mut self.text, rest, n);
        self.at += n;
        if rest.get(n) == Some(&b'"') {
            self.at += 1;
            return Ok(Node::new(STRING, start, n));
        }
        self.string_tail(start)
    }

    #[inline(never)]
    fn string_tail(&mut self, start: usize) -> Result<Node, Error> {
        let mut tag = STRING;
        loop {
            match self.input.get(self.at) {
                Some(b'"') => {
                    self.at += 1;
                    return Ok(Node::new(tag, start, self.text.len() - start));
                }
                Some(b'\\') => {
                    self.at += 1;
                    let ch = self.escape()?;
                    if ch.is_ascii() && special(ch as u8) {
                        tag = ESCAPED;
                    }
                    self.text.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
                    let rest = &self.input[self.at..];
                    let n = scan(rest);
                    append_prefix(&mut self.text, rest, n);
                    self.at += n;
                }
                Some(_) => return Err((self.at, "unescaped control character")),
                None => return Err((self.at, "unterminated string")),
            }
        }
    }

    #[inline]
    fn digits(&mut self, missing: &'static str) -> Result<(), Error> {
        let start = self.at;
        // For valid decimal digits neither adjustment carries into another
        // byte. Any carry or borrow from a nondigit is beyond the first
        // rejected byte in this little-endian word.
        const ONES: u64 = 0x0101_0101_0101_0101;
        const HIGH: u64 = 0x8080_8080_8080_8080;
        while let Some(bytes) = self.input[self.at..].first_chunk::<8>() {
            let word = u64::from_le_bytes(*bytes);
            let outside = word | word.wrapping_sub(48 * ONES) | word.wrapping_add(70 * ONES);
            if outside & HIGH != 0 {
                self.at += (outside & HIGH).trailing_zeros() as usize / 8;
                return if self.at == start { Err((start, missing)) } else { Ok(()) };
            }
            self.at += 8;
        }
        while self.current().is_ascii_digit() {
            self.at += 1;
        }
        if self.at == start { Err((start, missing)) } else { Ok(()) }
    }

    #[inline(always)]
    fn number(&mut self) -> Result<Node, Error> {
        let pos = self.at;
        if self.current() == b'-' {
            self.at += 1;
        }
        if self.current() == b'0' {
            self.at += 1;
            if self.current().is_ascii_digit() {
                return Err((self.at, "leading zero in number"));
            }
        } else {
            self.digits("expected digit")?;
        }
        if self.current() == b'.' {
            self.at += 1;
            self.digits("expected fractional digit")?;
        }
        if matches!(self.current(), b'e' | b'E') {
            self.at += 1;
            if matches!(self.current(), b'+' | b'-') {
                self.at += 1;
            }
            self.digits("expected exponent digit")?;
        }
        let offset = self.text.len();
        append_prefix(&mut self.text, &self.input[pos..], self.at - pos);
        Ok(Node::new(NUMBER, offset, self.at - pos))
    }

    #[inline(always)]
    fn literal<const N: usize>(&mut self, expected: &[u8; N], kind: u64) -> Result<Node, Error> {
        let rest = &self.input[self.at..];
        if rest.starts_with(expected) {
            self.at += N;
            return Ok(Node::new(kind, 0, 0));
        }
        Err(literal_error(rest, expected, self.at))
    }

    // Keep the first byte of the value for the next dispatch. It remains
    // unconsumed at self.at, just like the first element of an array.
    #[inline(always)]
    fn name(&mut self, byte: u8) -> Result<u8, Error> {
        if byte != b'"' {
            return Err((self.at, "expected object member name"));
        }
        let name = self.string()?;
        self.pending.push(name);
        if self.skip_space() != b':' {
            return Err((self.at, "expected colon after member name"));
        }
        self.at += 1;
        Ok(self.skip_space())
    }

    fn read(mut self, limit: usize) -> Result<Document, Error> {
        let mut open = Vec::new();
        let mut token = self.skip_space();
        'value: loop {
            let mut item = match token {
                b @ (b'[' | b'{') => {
                    if open.len() >= limit {
                        return Err((self.at, "maximum JSON nesting exceeded"));
                    }
                    self.at += 1;
                    let following = self.skip_space();
                    let kind = if b == b'[' { ARRAY } else { OBJECT };
                    if following == b + 2 {
                        self.at += 1;
                        Node::new(kind, 0, 0)
                    } else {
                        open.push(Frame { kind, first: self.pending.len() });
                        token = if kind == OBJECT { self.name(following)? } else { following };
                        continue;
                    }
                }
                b'"' => self.string()?,
                b't' => self.literal(b"true", TRUE)?,
                b'f' => self.literal(b"false", FALSE)?,
                b'n' => self.literal(b"null", NULL)?,
                b'-' | b'0'..=b'9' => self.number()?,
                _ => return Err((self.at, "expected JSON value")),
            };
            loop {
                let next = self.skip_space();
                let Some(frame) = open.last() else {
                    if self.at != self.input.len() {
                        return Err((self.at, "unexpected text after JSON value"));
                    }
                    self.nodes.push(item);
                    return Ok(Document { nodes: self.nodes, text: self.text });
                };
                self.pending.push(item);
                let kind = frame.kind;
                if next == b',' {
                    self.at += 1;
                    let following = self.skip_space();
                    token = if kind == OBJECT { self.name(following)? } else { following };
                    continue 'value;
                }
                if kind == ARRAY && next != b']' {
                    return Err((self.at, "expected comma or closing bracket"));
                }
                if kind == OBJECT && next != b'}' {
                    return Err((self.at, "expected comma or closing brace"));
                }
                self.at += 1;
                let first = frame.first;
                let group = &self.pending[first..];
                item = Node::new(kind, self.nodes.len(), group.len());
                self.nodes.extend_from_slice(group);
                self.pending.truncate(first);
                open.pop();
            }
        }
    }
}

pub(super) fn parse(bytes: &[u8], limit: i64) -> Result<Document, Error> {
    if limit < 0 {
        return Err((0, "negative maximum JSON depth"));
    }
    if bytes.len() > LIMIT {
        return Err((0, "JSON document too large"));
    }
    if let Err(e) = std::str::from_utf8(bytes) {
        return Err((e.valid_up_to(), "invalid UTF-8"));
    }
    let hint = bytes.len().min(65536);
    Reader {
        input: bytes,
        at: 0,
        text: Vec::with_capacity(hint),
        nodes: Vec::with_capacity(hint / 8),
        pending: Vec::with_capacity((hint / 16).min(64)),
    }
    .read(limit as usize)
}

pub(super) fn unique(nodes: &[Node], text: &[u8]) -> bool {
    for item in nodes {
        if item.tag() != OBJECT || item.len() < 4 {
            continue;
        }
        let fields = item.slice(nodes);
        if fields.len() <= 8 {
            for i in (2..fields.len()).step_by(2) {
                let key = fields[i];
                for prev in fields[..i].iter().step_by(2) {
                    if key.len() == prev.len() && key.slice(text) == prev.slice(text) {
                        return false;
                    }
                }
            }
        } else if fields.len() <= 128 {
            // The signature is a negative filter only. A collision checks
            // the actual decoded bytes in this object, including empty keys.
            let mut seen = 0u64;
            for i in (0..fields.len()).step_by(2) {
                let key = fields[i].slice(text);
                let bits = match key {
                    [] => 0,
                    [only] => *only as usize,
                    [a, .., z] => (key.len() * 13) ^ (*a as usize * 7) ^ (*z as usize),
                };
                let mask = 1u64 << (bits & 63);
                if seen & mask != 0
                    && fields[..i]
                        .iter()
                        .step_by(2)
                        .any(|p| p.len() == key.len() && p.slice(text) == key)
                {
                    return false;
                }
                seen |= mask;
            }
        } else {
            let mut seen = HashSet::with_capacity(fields.len() / 2);
            if fields.iter().step_by(2).any(|key| !seen.insert(key.slice(text))) {
                return false;
            }
        }
    }
    true
}

const fn escaped_byte(byte: u8) -> ([u8; 6], usize) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let short = match byte {
        b'"' | b'\\' => byte,
        8 => b'b',
        12 => b'f',
        b'\n' => b'n',
        b'\r' => b'r',
        b'\t' => b't',
        _ => {
            let high = HEX[byte as usize / 16];
            let low = HEX[byte as usize % 16];
            return ([b'\\', b'u', b'0', b'0', high, low], 6);
        }
    };
    ([b'\\', short, 0, 0, 0, 0], 2)
}

pub(super) fn escape(output: &mut Vec<u8>, bytes: &[u8]) {
    let mut from = 0;
    while from < bytes.len() {
        let n = scan(&bytes[from..]);
        output.extend_from_slice(&bytes[from..from + n]);
        from += n;
        let Some(&b) = bytes.get(from) else { break };
        let (escaped, size) = escaped_byte(b);
        output.extend_from_slice(&escaped[..size]);
        from += 1;
    }
}

#[inline]
fn quoted(output: &mut Vec<u8>, node: Node, text: &[u8]) {
    output.push(b'"');
    if node.tag() == STRING {
        append_prefix(output, &text[node.start()..], node.len());
    } else {
        escape(output, node.slice(text));
    }
    output.push(b'"');
}

pub(super) fn write(nodes: &[Node], text: &[u8], root: Node, output: &mut Vec<u8>) {
    if output.is_empty() {
        output.reserve((text.len() + nodes.len() * 3).min(65536));
    }
    render(nodes, text, root, output);
}

#[inline]
fn short_field(out: &mut Vec<u8>, key: Node, value: Node, text: &[u8]) -> bool {
    let quoted = match value.tag() {
        STRING => true,
        NUMBER => false,
        _ => return false,
    };
    if key.tag() != STRING || key.len() > 16 || value.len() > 16 {
        return false;
    }
    let Some(name) = text[key.start()..].first_chunk::<16>() else { return false };
    let Some(body) = text[value.start()..].first_chunk::<16>() else { return false };
    let first = out.len();
    // A complete field fits in two 16-byte windows and five punctuation
    // bytes. Only the selected text prefixes survive the final truncation.
    out.extend_from_slice(&[b'"'; 37]);
    let dst = &mut out[first..];
    dst[1..17].copy_from_slice(name);
    dst[key.len() + 1] = b'"';
    dst[key.len() + 2] = b':';
    dst[key.len() + 3] = b'"';
    let start = key.len() + 3 + usize::from(quoted);
    dst[start..start + 16].copy_from_slice(body);
    let end = start + value.len();
    dst[end] = b'"';
    out.truncate(first + end + usize::from(quoted));
    true
}

pub(super) fn members(nodes: &[Node], text: &[u8], root: Node, output: &mut Vec<u8>) {
    debug_assert_eq!(root.tag(), OBJECT);
    for (index, pair) in root.slice(nodes).chunks_exact(2).enumerate() {
        if index != 0 {
            output.push(b',');
        }
        if !short_field(output, pair[0], pair[1], text) {
            quoted(output, pair[0], text);
            output.push(b':');
            render(nodes, text, pair[1], output);
        }
    }
}

fn render(nodes: &[Node], text: &[u8], root: Node, output: &mut Vec<u8>) {
    // Keep shallow cursors inline. A deeper subtree continues on the
    // explicit stack; nesting never adds native calls.
    let mut inline = [(false, &nodes[..0]); 8];
    let mut depth = 0;
    let mut extra = Vec::new();
    let mut node = root;
    loop {
        match node.tag() {
            NULL => output.extend_from_slice(b"null"),
            FALSE => output.extend_from_slice(b"false"),
            TRUE => output.extend_from_slice(b"true"),
            NUMBER => append_prefix(output, &text[node.start()..], node.len()),
            STRING | ESCAPED => quoted(output, node, text),
            kind => {
                let object = kind == OBJECT;
                output.push(if object { b'{' } else { b'[' });
                if node.len() != 0 {
                    let group = node.slice(nodes);
                    if object {
                        quoted(output, group[0], text);
                        output.push(b':');
                    }
                    node = group[object as usize];
                    let cursor = (object, &group[1 + object as usize..]);
                    if depth < inline.len() {
                        inline[depth] = cursor;
                    } else {
                        extra.push(cursor);
                    }
                    depth += 1;
                    continue;
                }
                output.push(if object { b'}' } else { b']' });
            }
        }
        loop {
            if depth == 0 {
                return;
            }
            let (object, group) = if depth <= inline.len() {
                &mut inline[depth - 1]
            } else {
                &mut extra[depth - inline.len() - 1]
            };
            if group.is_empty() {
                let end = if *object { b'}' } else { b']' };
                if depth > inline.len() {
                    extra.pop();
                }
                depth -= 1;
                output.push(end);
            } else {
                output.push(b',');
                if *object {
                    quoted(output, group[0], text);
                    output.push(b':');
                }
                node = group[*object as usize];
                *group = &group[1 + *object as usize..];
                break;
            }
        }
    }
}
