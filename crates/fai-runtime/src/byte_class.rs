//! Bounded prefix scans over arbitrary byte classes and compiled literal tables.

use crate::{Value, bytes_bytes, fai_drop, from_bool, string_bytes, unbox_int};

/// Compile all 256 membership bits for scalar lookup and the same two
/// 16-byte shuffle masks used by the vector scanner. The native object stores
/// just these bytes, with no pointers or target-dependent integer layout.
pub fn byte_class_table(words: [u64; 4]) -> [u8; 288] {
    let mut table = [0; 288];
    for (byte, slot) in table[..256].iter_mut().enumerate() {
        *slot = ((words[byte / 64] >> (byte % 64)) & 1) as u8;
    }
    let (lower, upper) = tables(words);
    table[256..272].copy_from_slice(&lower);
    table[272..].copy_from_slice(&upper);
    table
}

#[inline]
fn table_prefix(bytes: &[u8], table: &[u8; 288]) -> usize {
    // Short fields often have a long suffix belonging to later fields.
    // Inspect the first group before dispatching a longer vector scan.
    let scalar = |range: &[u8]| range.iter().take_while(|&&b| table[usize::from(b)] != 0).count();
    if bytes.len() < 64 {
        return scalar(bytes);
    }
    let first = scalar(&bytes[..16]);
    if first != 16 {
        return first;
    }
    let at = first
        + vector_prefix(&bytes[first..], || {
            let (masks, _) = table[256..].as_chunks::<16>();
            (masks[0], masks[1])
        });
    at + scalar(&bytes[at..])
}

/// Borrow a String and test the bytes in its visible window against a
/// compiler-provided table from [`byte_class_table`].
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_bytes_all_table(s: Value, table: &[u8; 288]) -> Value {
    // SAFETY: the caller retains the String and any slice base during the scan.
    let bytes = unsafe { string_bytes(s) };
    from_bool(table_prefix(bytes, table) == bytes.len())
}

/// Find the first excluded byte in a borrowed, clamped range. A reversed
/// range is empty and returns its clamped starting offset.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_span_table(
    bytes: Value,
    start: i64,
    end: i64,
    table: &[u8; 288],
) -> i64 {
    // SAFETY: the caller retains the Bytes value throughout the scan.
    let bytes = unsafe { bytes_bytes(bytes) };
    let start = start.clamp(0, bytes.len() as i64);
    let end = end.clamp(start, bytes.len() as i64);
    start + table_prefix(&bytes[start as usize..end as usize], table) as i64
}

/// Test all bytes of a borrowed UTF-8 String against four raw class words.
/// Bit `b % 64` of word `b / 64` selects byte `b`. Empty strings always match.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_bytes_all_raw(s: Value, a: i64, b: i64, c: i64, d: i64) -> Value {
    // SAFETY: the caller retains the String, including any slice base, during the scan.
    let bytes = unsafe { string_bytes(s) };
    from_bool(prefix(bytes, [a as u64, b as u64, c as u64, d as u64]) == bytes.len())
}

/// Borrow the String and consume the four uniform Int arguments.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_bytes_all_borrowed(
    s: Value,
    a: Value,
    b: Value,
    c: Value,
    d: Value,
) -> Value {
    let [a, b, c, d] = [a, b, c, d].map(|word| {
        let raw = unbox_int(word);
        fai_drop(word);
        raw
    });
    fai_string_bytes_all_raw(s, a, b, c, d)
}

/// Test all UTF-8 bytes against a byte class, consuming all five arguments.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_bytes_all(s: Value, a: Value, b: Value, c: Value, d: Value) -> Value {
    let result = fai_string_bytes_all_borrowed(s, a, b, c, d);
    fai_drop(s);
    result
}

#[inline]
fn scalar(bytes: &[u8], words: [u64; 4]) -> usize {
    bytes.iter().take_while(|&&b| words[usize::from(b >> 6)] & (1 << (b & 63)) != 0).count()
}

/// Count the initial bytes in the class. Short prefixes use the scalar scan
/// without building lookup tables or checking processor features.
#[inline]
pub(super) fn prefix(bytes: &[u8], words: [u64; 4]) -> usize {
    if bytes.len() < 512 {
        return scalar(bytes, words);
    }
    // A large input can still have a short matching run. Keep that run scalar
    // before paying for tables, even when many more bytes follow its terminator.
    let first = scalar(&bytes[..128], words);
    if first != 128 {
        return first;
    }
    first + long_prefix(&bytes[first..], words)
}

#[inline(never)]
fn long_prefix(bytes: &[u8], words: [u64; 4]) -> usize {
    let at = vector_prefix(bytes, || tables(words));
    at + scalar(&bytes[at..], words)
}

type Masks = ([u8; 16], [u8; 16]);

// Skip accepted groups. The caller checks any tail, which may start at
// the first rejected byte or at the beginning of its vector.
#[inline]
fn vector_prefix(bytes: &[u8], masks: impl FnOnce() -> Masks) -> usize {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    if std::arch::is_x86_feature_detected!("ssse3") {
        // SAFETY: runtime detection establishes SSSE3; the callee bounds every load.
        return unsafe { x86_prefix(bytes, masks) };
    }
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    if std::arch::is_aarch64_feature_detected!("neon") {
        // SAFETY: runtime detection establishes NEON; the callee bounds every load.
        return unsafe { arm_prefix(bytes, masks) };
    }
    #[cfg(any(miri, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
    let _ = (bytes, masks);
    0
}

// Each low nibble selects a byte whose bits encode the eight high nibbles in
// one half of the class. Arbitrary classes need only these two 16-byte tables.
fn tables(words: [u64; 4]) -> Masks {
    let mut lower = [0u8; 16];
    let mut upper = [0u8; 16];
    for (low, (lower_byte, upper_byte)) in lower.iter_mut().zip(&mut upper).enumerate() {
        for high in 0..8 {
            let byte = (high << 4) | low;
            *lower_byte |= (((words[byte >> 6] >> (byte & 63)) & 1) as u8) << high;
            *upper_byte |= (((words[2 + (byte >> 6)] >> (byte & 63)) & 1) as u8) << high;
        }
    }
    (lower, upper)
}

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "ssse3")]
unsafe fn x86_prefix(bytes: &[u8], masks: impl FnOnce() -> Masks) -> usize {
    let (lower, upper) = masks();
    use std::arch::x86_64::*;

    // SAFETY: both arrays have exactly 16 initialized bytes; unaligned loads are
    // allowed. Every input load is guarded by at least 16 remaining slice bytes.
    unsafe {
        let lower = _mm_loadu_si128(lower.as_ptr().cast());
        let upper = _mm_loadu_si128(upper.as_ptr().cast());
        let bits = _mm_setr_epi8(1, 2, 4, 8, 16, 32, 64, -128, 1, 2, 4, 8, 16, 32, 64, -128);
        let zero = _mm_setzero_si128();
        let mut index = 0;
        while bytes.len() - index >= 16 {
            let input = _mm_loadu_si128(bytes.as_ptr().add(index).cast());
            let low = _mm_and_si128(input, _mm_set1_epi8(15));
            let high = _mm_and_si128(_mm_srli_epi16::<4>(input), _mm_set1_epi8(7));
            let upper_half = _mm_cmpgt_epi8(zero, input);
            let masks = _mm_or_si128(
                _mm_and_si128(upper_half, _mm_shuffle_epi8(upper, low)),
                _mm_andnot_si128(upper_half, _mm_shuffle_epi8(lower, low)),
            );
            let present = _mm_and_si128(masks, _mm_shuffle_epi8(bits, high));
            let rejected = _mm_movemask_epi8(_mm_cmpeq_epi8(present, zero)) as u32;
            if rejected != 0 {
                return index + rejected.trailing_zeros() as usize;
            }
            index += 16;
        }
        index
    }
}

#[cfg(all(target_arch = "aarch64", not(miri)))]
#[target_feature(enable = "neon")]
unsafe fn arm_prefix(bytes: &[u8], masks: impl FnOnce() -> Masks) -> usize {
    let (lower, upper) = masks();
    use std::arch::aarch64::*;

    // SAFETY: the tables contain 16 initialized bytes, and each input load is
    // guarded by 16 remaining bytes. NEON permits unaligned byte loads.
    unsafe {
        let lower = vld1q_u8(lower.as_ptr());
        let upper = vld1q_u8(upper.as_ptr());
        let zero = vdupq_n_u8(0);
        let mut index = 0;
        while bytes.len() - index >= 16 {
            let input = vld1q_u8(bytes.as_ptr().add(index));
            let low = vandq_u8(input, vdupq_n_u8(15));
            let high = vandq_u8(vshrq_n_u8::<4>(input), vdupq_n_u8(7));
            let masks = vbslq_u8(
                vcgeq_u8(input, vdupq_n_u8(128)),
                vqtbl1q_u8(upper, low),
                vqtbl1q_u8(lower, low),
            );
            let bit = vshlq_u8(vdupq_n_u8(1), vreinterpretq_s8_u8(high));
            if vmaxvq_u8(vceqq_u8(vandq_u8(masks, bit), zero)) != 0 {
                return index;
            }
            index += 16;
        }
        index
    }
}

#[cfg(test)]
#[path = "byte_class_tests.rs"]
mod tests;
