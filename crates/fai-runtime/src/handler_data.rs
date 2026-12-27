//! Bound the amount of immutable HTTP handler data whose reference counts
//! workers share. The serving scope owns an ordinary Fai array. It retains
//! the original handler in slot zero and releases the copies with that array.

use crate::{
    ARRAY_ELEMS_OFFSET, ARRAY_LEN_OFFSET, CLOSURE_ARITY_OFFSET, CLOSURE_CODE_OFFSET,
    CLOSURE_ENV_COUNT_OFFSET, CLOSURE_ENV_OFFSET, FAI_UNIT, KIND_ARRAY, KIND_CLOSURE, KIND_DATA,
    KIND_PAP, KIND_STRING, MT_FLAG, PAP_ARGS_OFFSET, PAP_FUNC_OFFSET, PAP_NARGS_OFFSET, Value,
    alloc_array, array_obj_is_float, as_obj, data_len, data_offset, data_scalars, data_tag_of,
    fai_array_push, fai_array_with_capacity, fai_drop, fai_dup, fai_make_closure, fai_make_data,
    from_obj, header_word, imm_int, is_boxed, make_pap, make_string, object_kind, read_i64,
    read_ptr, read_u64, scheduler, string_bytes, unbox_int, write_i64,
};

const COPIES: usize = 64;
const DEPTH: usize = 8;
const WIDTH: usize = 16;
const BUDGET: usize = 512;

// The source owns every input slot throughout construction. Each recursive
// call returns one owner. Charge before descending, including repeated edges
// to the same value: a small graph can have exponentially many paths.
fn snapshot(value: Value, budget: &mut usize, level: usize) -> Value {
    if !is_boxed(value) || level >= DEPTH || *budget < 8 {
        return fai_dup(value);
    }
    let p = as_obj(value);
    // SAFETY: the live source retains all children. Only shared heap cells
    // with the indicated layout enter the walk. In particular, a raw Float
    // slot must never be interpreted as a reference. Native resources and
    // opaque storage kinds always retain their original owners.
    unsafe {
        if header_word(p) & MT_FLAG == 0 {
            return fai_dup(value);
        }
        let kind = object_kind(p);
        let (size, offset) = match kind {
            KIND_CLOSURE => (read_u64(p, CLOSURE_ENV_COUNT_OFFSET) as usize, CLOSURE_ENV_OFFSET),
            KIND_PAP => (read_u64(p, PAP_NARGS_OFFSET) as usize, PAP_ARGS_OFFSET),
            KIND_DATA if data_scalars(p) == 0 => (data_len(p), data_offset(p)),
            KIND_ARRAY if !array_obj_is_float(p) => {
                (read_u64(p, ARRAY_LEN_OFFSET) as usize, ARRAY_ELEMS_OFFSET)
            }
            KIND_STRING => {
                let bytes = string_bytes(value);
                if bytes.len() <= 32 {
                    *budget -= 8;
                    return make_string(bytes);
                }
                return fai_dup(value);
            }
            _ => return fai_dup(value),
        };
        // Seven words cover every eligible header, including the closure
        // entry and arity. Each copied cell consumes at least eight words.
        if size == 0 || size > WIDTH || size + 7 > *budget {
            return fai_dup(value);
        }
        *budget -= size + 7;
        let mut words = [FAI_UNIT; WIDTH];
        for (i, slot) in words[..size].iter_mut().enumerate() {
            *slot = snapshot(read_i64(p, offset + 8 * i), budget, level + 1);
        }
        // Transfer exactly the initialized prefix into a normal local
        // allocation. Ordinary task publication will mark it shared.
        match kind {
            KIND_CLOSURE => fai_make_closure(
                read_ptr(p, CLOSURE_CODE_OFFSET),
                read_u64(p, CLOSURE_ARITY_OFFSET),
                size as u64,
                words.as_ptr(),
            ),
            KIND_PAP => {
                make_pap(fai_dup(read_i64(p, PAP_FUNC_OFFSET)), words.as_ptr(), size as u64)
            }
            KIND_DATA => fai_make_data(data_tag_of(value), size as i64, words.as_ptr()),
            KIND_ARRAY => {
                let out = alloc_array(size, size);
                for (i, slot) in words[..size].iter().enumerate() {
                    write_i64(out, ARRAY_ELEMS_OFFSET + 8 * i, *slot);
                }
                from_obj(out)
            }
            _ => unreachable!(),
        }
    }
}

/// Build a nonempty handler array once per managed plaintext listener.
#[unsafe(no_mangle)]
pub extern "C" fn fai_net_handler_array(handler: Value) -> Value {
    handlers(handler, scheduler::pool_size())
}

fn handlers(handler: Value, workers: usize) -> Value {
    let count = workers.clamp(1, COPIES);
    let mut out = fai_array_push(fai_array_with_capacity(imm_int(count as i64)), handler);
    for _ in 1..count {
        let mut budget = BUDGET;
        // Slot zero retains the source throughout construction. A callback
        // with no eligible environment needs only that slot.
        let copy = snapshot(handler, &mut budget, 0);
        if copy == handler {
            fai_drop(copy);
            break;
        }
        out = fai_array_push(out, copy);
    }
    out
}

/// Choose a slot when initializing a connection. The selected handler
/// stays valid if the reader resumes on another worker.
#[unsafe(no_mangle)]
pub extern "C" fn fai_net_handler_slot(count: Value) -> Value {
    let len = unbox_int(count).clamp(1, COPIES as i64) as usize;
    fai_drop(count);
    imm_int((scheduler::worker_index() % len) as i64)
}

#[cfg(test)]
mod tests;
