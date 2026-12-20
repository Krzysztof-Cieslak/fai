//! Recycle the fixed-size receive buffers used for buffered HTTP bodies.
//! Only a dead, still byte-typed receive buffer can enter the current thread's
//! cache. Its backing allocation stays charged while cached.

use std::cell::Cell;

use super::{
    Descriptor, KIND_BYTES, RC_OFFSET, SIZE_OFFSET, STRING_BYTES_OFFSET, alloc_obj, descriptor,
    note_alloc, note_free, read_u64, system_dealloc, write_u64,
};

// Match the full read size in Http.readRequestSized. Other requests, including
// the final short batch, retain their exact layouts and allocation policy.
pub(super) const CAPACITY: usize = 15 * 1024;
const SIZE: usize = STRING_BYTES_OFFSET + CAPACITY;
const LIMIT: usize = 64;
const _: () = assert!(
    SIZE.is_multiple_of(super::ALIGN)
        && SIZE > super::MAX_POOLED_SIZE
        && SIZE < super::large_pages::THRESHOLD
        && LIMIT * SIZE <= 1024 * 1024
);

// All Bytes operations dispatch by kind. Retagging as a String naturally
// opts out of recycling; the original system allocation is still valid.
pub(super) static DESCRIPTOR: Descriptor = descriptor(KIND_BYTES, "TcpReceiveBytes");

struct Cache {
    slots: [Cell<*mut u8>; LIMIT],
    len: Cell<usize>,
}

impl Cache {
    fn take(&self) -> Option<*mut u8> {
        let index = self.len.get().checked_sub(1)?;
        self.len.set(index);
        Some(self.slots[index].replace(std::ptr::null_mut()))
    }

    fn put(&self, p: *mut u8) -> bool {
        let index = self.len.get();
        if index == LIMIT {
            return false;
        }
        self.slots[index].set(p);
        self.len.set(index + 1);
        true
    }

    fn drain(&self) {
        while let Some(p) = self.take() {
            // SAFETY: every occupied slot exclusively owns a dead SIZE-byte
            // allocation. The logical object was released on cache insertion.
            unsafe { system_dealloc(p, SIZE) };
        }
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        self.drain();
    }
}

#[cfg(test)]
pub(super) fn drain_test_cache() {
    CACHE.with(Cache::drain);
}

thread_local! {
    static CACHE: Cache = const { Cache {
        slots: [const { Cell::new(std::ptr::null_mut()) }; LIMIT],
        len: Cell::new(0),
    } };
}

/// Obtain private storage before a read. The caller resets length and initializes
/// the entire payload before lending it to the socket, including after reuse.
#[inline(never)]
pub(super) fn allocate() -> *mut u8 {
    let Ok(Some(p)) = CACHE.try_with(Cache::take) else {
        return alloc_obj(SIZE, &DESCRIPTOR);
    };
    // SAFETY: removing the slot transfers exclusive ownership. The cache
    // leaves the descriptor and size intact; reset all count and sharing bits.
    unsafe { write_u64(p, RC_OFFSET, 1) };
    note_alloc(SIZE);
    p
}

/// Return storage to the final owner's thread, which can differ from the one
/// that started the read. No thread-local pointer survives a suspension.
///
/// # Safety
/// `p` is a dead object from `allocate` with its original descriptor.
#[inline(never)]
pub(super) unsafe fn recycle(p: *mut u8) {
    // SAFETY: the object still has its initialized extended header.
    debug_assert_eq!(unsafe { read_u64(p, SIZE_OFFSET) } as usize, SIZE);
    if !matches!(CACHE.try_with(|cache| cache.put(p)), Ok(true)) {
        // SAFETY: the full or unavailable cache did not take ownership.
        unsafe { system_dealloc(p, SIZE) };
    }
    note_free(SIZE);
}
