//! Borrowed structural walks. Only unfinished siblings need a comparison
//! cursor. Hashing also saves each parent's accumulator for the final mix.

use super::*;
use std::cmp::Ordering;

/// The unread suffix of a data cell or uniform array. Scalar bits shift
/// with the cursor, so fields beyond the first 64 are always uniform.
#[derive(Clone, Copy)]
struct Slots<'a> {
    words: &'a [Value],
    scalars: u64,
}

impl<'a> Slots<'a> {
    /// # Safety
    /// The initialized slots at `offset` must remain immutable and reachable
    /// from a borrowed root throughout `'a`.
    #[inline]
    unsafe fn new(value: Value, offset: usize, count: usize, scalars: u64) -> Self {
        // SAFETY: the caller supplies the aligned payload and its live length.
        let words =
            unsafe { std::slice::from_raw_parts(as_obj(value).add(offset).cast::<Value>(), count) };
        Self { words, scalars }
    }

    #[inline]
    fn take(&mut self) -> (Value, bool) {
        let first = self.words[0];
        self.words = &self.words[1..];
        let raw = self.scalars & 1 != 0;
        self.scalars >>= 1;
        (first, raw)
    }
}

// Equality can reject differing lengths before inspecting any element,
// while ordering must compare the common prefix first. Keep the two
// specializations in sync for mixed layouts and function diagnostics.
#[inline]
fn floats<const ORDER: bool>(a: u64, b: u64) -> Ordering {
    if ORDER { f64::from_bits(a).total_cmp(&f64::from_bits(b)) } else { a.cmp(&b) }
}

#[inline]
fn bytes<const ORDER: bool>(a: &[u8], b: &[u8]) -> Ordering {
    if ORDER {
        a.cmp(b)
    } else if a == b {
        Ordering::Equal
    } else {
        Ordering::Less
    }
}

#[inline]
fn leaf<const ORDER: bool>(a: Value, b: Value, kind: u64) -> Ordering {
    // SAFETY: the caller checked both boxed kinds, including the cross-layout
    // String case. Both objects remain borrowed through the comparison.
    unsafe {
        match kind {
            KIND_INT => {
                read_i64(as_obj(a), INT_VALUE_OFFSET).cmp(&read_i64(as_obj(b), INT_VALUE_OFFSET))
            }
            KIND_FLOAT => floats::<ORDER>(
                read_u64(as_obj(a), FLOAT_VALUE_OFFSET),
                read_u64(as_obj(b), FLOAT_VALUE_OFFSET),
            ),
            KIND_STRING | KIND_STRING_SLICE => bytes::<ORDER>(string_bytes(a), string_bytes(b)),
            KIND_BYTES => bytes::<ORDER>(bytes_bytes(a), bytes_bytes(b)),
            KIND_NONE => Ordering::Equal,
            KIND_REGEX => regex_engine::compare(a, b),
            KIND_COMPRESSION => compression::compare(a, b),
            KIND_TEXT_PAIRS => text_pairs::compare(a, b),
            kind if is_resource_kind(kind) => resource_identity(a).cmp(&resource_identity(b)),
            _ => Ordering::Less,
        }
    }
}

#[inline]
fn different<const ORDER: bool>(a: Value, b: Value, ka: Option<u64>, kb: Option<u64>) -> Ordering {
    if ka.is_some_and(is_string_kind) && kb.is_some_and(is_string_kind) {
        return leaf::<ORDER>(a, b, KIND_STRING);
    }
    if !ORDER {
        return Ordering::Less;
    }
    // For like-typed operands of different physical kinds, a sentinel
    // precedes any payload, a nullary tag competes with a boxed constructor,
    // and a full-width integer competes with a tagged one.
    if ka == Some(KIND_NONE) {
        Ordering::Less
    } else if kb == Some(KIND_NONE) {
        Ordering::Greater
    } else if ka.or(kb) == Some(KIND_DATA) {
        data_tag(a).cmp(&data_tag(b))
    } else {
        unbox_int(a).cmp(&unbox_int(b))
    }
}

/// Compare two complete borrowed values. For equality only the distinction
/// between Equal and unequal is significant.
pub(super) fn compare<const ORDER: bool>(a: Value, b: Value) -> Ordering {
    let (ka, kb) = (comparable_kind(a), comparable_kind(b));
    if ka != kb {
        return different::<ORDER>(a, b, ka, kb);
    }
    match ka {
        None => a.cmp(&b),
        Some(kind @ (KIND_DATA | KIND_ARRAY)) => walk::<ORDER>(a, b, kind),
        Some(kind) => leaf::<ORDER>(a, b, kind),
    }
}

fn walk<const ORDER: bool>(mut a: Value, mut b: Value, mut kind: u64) -> Ordering {
    let mut pending = Work::<(Slots, Slots), 4>::empty();
    'descend: loop {
        // SAFETY: both operands have the checked aggregate kind. The caller
        // keeps both roots alive throughout the walk. Slices never include
        // header words (which may be changing) or uninitialized capacity.
        let (mut left, mut right) = unsafe {
            if kind == KIND_DATA {
                let x = DataShape::read(as_obj(a));
                let y = DataShape::read(as_obj(b));
                if x.tag != y.tag {
                    return x.tag.cmp(&y.tag);
                }
                if x.fields != y.fields {
                    // A suspended function can share its cell with a variable
                    // number of captures. Its first logical field is still a
                    // function, so a comparison must reach the same diagnostic
                    // before observing either environment's physical width.
                    if x.fields > 0 && y.fields > 0 && (x.scalars | y.scalars) & 1 == 0 {
                        // SAFETY: both shapes have an initialized uniform first
                        // slot and the borrowed roots keep both values live.
                        comparable_kind(read_i64(as_obj(a), x.offset));
                        comparable_kind(read_i64(as_obj(b), y.offset));
                    }
                    return x.fields.cmp(&y.fields);
                }
                (
                    Slots::new(a, x.offset, x.fields, x.scalars),
                    Slots::new(b, y.offset, y.fields, y.scalars),
                )
            } else {
                let (n, m) = (array_len(a), array_len(b));
                if !ORDER && n != m {
                    return n.cmp(&m);
                }
                let mut x = Slots::new(a, ARRAY_ELEMS_OFFSET, n, 0);
                let mut y = Slots::new(b, ARRAY_ELEMS_OFFSET, m, 0);
                if n > 0 && m > 0 && array_obj_is_float(as_obj(a)) {
                    // Nonempty arrays of the same type share the raw layout.
                    for (&u, &v) in x.words.iter().zip(y.words) {
                        if u != v {
                            return floats::<ORDER>(u as u64, v as u64);
                        }
                    }
                    if n != m {
                        return n.cmp(&m);
                    }
                    x.words = &[];
                    y.words = &[];
                }
                (x, y)
            }
        };
        loop {
            while !left.words.is_empty() && !right.words.is_empty() {
                let (x, raw_x) = left.take();
                let (y, raw_y) = right.take();
                let result = if raw_x || raw_y {
                    floats::<ORDER>(float_slot_bits(x, raw_x), float_slot_bits(y, raw_y))
                } else if !is_boxed(x) && !is_boxed(y) {
                    x.cmp(&y)
                } else if !left.words.is_empty()
                    && let Some(xs) = immediate_pair(x)
                    && let Some(ys) = immediate_pair(y)
                {
                    xs.cmp(&ys)
                } else {
                    let (kx, ky) = (comparable_kind(x), comparable_kind(y));
                    if kx != ky {
                        different::<ORDER>(x, y, kx, ky)
                    } else if let Some(child @ (KIND_DATA | KIND_ARRAY)) = kx {
                        // Two equal immediate siblings have no remaining work
                        // or possible function diagnostic. No other slot may
                        // be inspected before the current child completes.
                        let complete = left.words.is_empty() && right.words.is_empty()
                            || (left.words.len() == 1
                                && right.words.len() == 1
                                && (left.scalars | right.scalars) & 1 == 0
                                && !is_boxed(left.words[0])
                                && left.words[0] == right.words[0]);
                        if !complete {
                            pending.push((left, right));
                        }
                        (a, b, kind) = (x, y, child);
                        continue 'descend;
                    } else {
                        leaf::<ORDER>(x, y, kx.expect("at least one boxed operand"))
                    }
                };
                if result != Ordering::Equal {
                    return result;
                }
            }
            if left.words.len() != right.words.len() {
                return left.words.len().cmp(&right.words.len());
            }
            let Some(next) = pending.pop() else { return Ordering::Equal };
            (left, right) = next;
        }
    }
}

/// # Safety
/// `value` is a borrowed aggregate of the supplied kind, live throughout `'a`.
#[inline]
unsafe fn start_hash<'a>(value: Value, kind: u64) -> (Slots<'a>, u64) {
    // SAFETY: the checked kind determines the layout. Only the initialized
    // range is borrowed, for at most the lifetime of the original root.
    unsafe {
        if kind == KIND_DATA {
            let shape = DataShape::read(as_obj(value));
            let seed = mix64(shape.tag ^ (shape.fields as u64).rotate_left(32));
            (Slots::new(value, shape.offset, shape.fields, shape.scalars), seed)
        } else {
            let n = array_len(value);
            let mut seed = mix64((n as u64).rotate_left(17) ^ 0xA5A5_A5A5_A5A5_A5A5);
            let mut contents = Slots::new(value, ARRAY_ELEMS_OFFSET, n, 0);
            if n > 0 && array_obj_is_float(as_obj(value)) {
                for &bits in contents.words {
                    seed = hash_combine(seed, bits as u64);
                }
                contents.words = &[];
            }
            (contents, seed)
        }
    }
}

/// Each aggregate must mix its completed children in their original order.
/// A last-child descent saves just one word, even along a long list spine.
pub(super) fn hash(value: Value, kind: u64) -> u64 {
    let mut ancestors = Work::<u64, 32>::empty();
    let mut siblings = Work::<(usize, Slots), 4>::empty();
    // SAFETY: the checked root and its entire graph are borrowed until return.
    let (mut slots, mut h) = unsafe { start_hash(value, kind) };
    'descend: loop {
        while !slots.words.is_empty() {
            let (word, raw) = slots.take();
            let part = if raw {
                word as u64
            } else if !is_boxed(word) {
                (word >> 1) as u64
            } else {
                // SAFETY: this is a live boxed child of a borrowed aggregate.
                let child = unsafe { object_kind(as_obj(word)) };
                match child {
                    KIND_INT => unbox_int(word) as u64,
                    KIND_FLOAT => unbox_float(word).to_bits(),
                    KIND_DATA | KIND_ARRAY => {
                        if !slots.words.is_empty() {
                            if let Some(pair) = immediate_pair(word) {
                                h = hash_combine(h, hash_immediate_pair(pair));
                                continue;
                            }
                            siblings.push((ancestors.depth(), slots));
                        }
                        ancestors.push(h);
                        // SAFETY: this checked child is live through the root.
                        (slots, h) = unsafe { start_hash(word, child) };
                        continue 'descend;
                    }
                    _ => hash_leaf(word, child),
                }
            };
            h = hash_combine(h, part);
        }
        let resume = siblings.pop();
        let depth = resume.map_or(0, |(depth, _)| depth);
        while ancestors.depth() > depth {
            let parent = ancestors.pop().expect("nonempty ancestor stack");
            h = hash_combine(parent, mix64(h));
        }
        let Some((_, rest)) = resume else { return mix64(h) };
        slots = rest;
    }
}
