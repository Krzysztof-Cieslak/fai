//! Large objects use independent mappings. Active workers can reuse a small
//! number of dead mappings until the next idle or quiescent boundary.

use std::alloc::Layout;
use std::sync::Mutex;

/// Minimum object size allocated independently of the host allocator's arenas.
pub(super) const THRESHOLD: usize = 16 * 1024;

// Common buffer payloads start 32 bytes after the object pointer. Bias the
// page-aligned allocation so their first slot/byte starts on a cache line.
const BIAS: usize = 32;

// Four classes of complete reservations. This rounding is independent of
// OS page size and never changes the capacity exposed to the Fai object.
const STEP: usize = 4 * 1024;
const CLASSES: usize = 4;
const MAX_SPARE: usize = THRESHOLD + CLASSES * STEP;
const PER_CLASS: usize = 2;
const _: () = assert!(CLASSES * PER_CLASS * MAX_SPARE <= 256 * 1024);
const _: () = assert!(BIAS >= size_of::<usize>());

struct Mapping {
    base: *mut u8,
    size: usize,
}

// SAFETY: a Mapping has exclusive ownership of a region containing no
// live object. The mutex serializes transfers and quiescent reclamation.
unsafe impl Send for Mapping {}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: the pointer and length recover the whole reservation,
        // exclusively owned by this mapping, after all Fai aliases died.
        unsafe { unmap(self.base, self.size) };
        super::allocation_stats::release(super::allocation_stats::Kind::Mapped, self.size);
    }
}

#[derive(Default)]
pub(crate) struct Spares {
    blocks: Mutex<[[Option<Mapping>; PER_CLASS]; CLASSES]>,
}

impl Spares {
    fn class(mapped: usize) -> usize {
        debug_assert!(mapped > THRESHOLD && mapped <= MAX_SPARE && mapped.is_multiple_of(STEP));
        (mapped - THRESHOLD) / STEP - 1
    }

    fn take(&self, mapped: usize) -> Option<Mapping> {
        let mut blocks = self.blocks.lock().expect("page cache");
        // Prefer an exact fit. One additional size class can absorb short
        // shifts in demand without retaining much larger reservations.
        blocks[Self::class(mapped)..].iter_mut().take(2).flatten().find_map(Option::take)
    }

    fn put(&self, region: Mapping) {
        let mut blocks = self.blocks.lock().expect("page cache");
        if let Some(slot) = blocks[Self::class(region.size)].iter_mut().find(|p| p.is_none()) {
            *slot = Some(region);
        }
    }

    /// Return every idle mapping to the OS while excluding a concurrent
    /// quiescence check. Each occupied slot owns and accounts for its region.
    pub(crate) fn trim(&self) {
        let mut blocks = self.blocks.lock().expect("page cache");
        for slot in blocks.iter_mut().flatten() {
            *slot = None;
        }
    }
}

/// Allocates an aligned object region with room for the common buffer prefix.
pub(super) fn allocate(size: usize) -> *mut u8 {
    let mapped = reservation_size(size).unwrap_or_else(|| super::fai_allocation_size_panic());
    let base = if mapped <= MAX_SPARE
        && let Some(cache) = super::scheduler::page_spares()
        && let Some(region) = cache.take(mapped)
    {
        debug_assert!(region.size == mapped || region.size == mapped + STEP);
        std::mem::ManuallyDrop::new(region).base
    } else {
        let base = map(mapped);
        super::allocation_stats::acquire(super::allocation_stats::Kind::Mapped, mapped);
        if mapped <= MAX_SPARE {
            // SAFETY: the aligned, private prefix has space for a usize.
            // The reservation size stays constant across smaller reuses.
            unsafe { base.cast::<usize>().write(mapped) };
        }
        base
    };
    // SAFETY: map allocated the requested object plus the fixed prefix.
    unsafe { base.add(BIAS) }
}

fn reservation_size(size: usize) -> Option<usize> {
    let requested = size.checked_add(BIAS).filter(|n| *n <= (super::MAX_ALLOCATION_SIZE & !63))?;
    Some(if requested <= MAX_SPARE { requested.next_multiple_of(STEP) } else { requested })
}

/// Releases an exclusively owned object region.
///
/// # Safety
/// `memory` and `size` are the unchanged pointer/length from [`allocate`], and no
/// live value or outstanding borrow can access the allocation again.
pub(super) unsafe fn release(memory: *mut u8, size: usize) {
    // SAFETY: subtracting the private prefix recovers the mapping base.
    let base = unsafe { memory.sub(BIAS) };
    let requested = reservation_size(size).expect("live mapping has a valid size");
    let actual = if requested <= MAX_SPARE {
        // SAFETY: allocation initialized the private size word for every
        // reusable mapping. Fai objects start after that word.
        unsafe { base.cast::<usize>().read() }
    } else {
        requested
    };
    debug_assert!(actual == requested || actual == requested + STEP);
    let region = Mapping { base, size: actual };
    if region.size <= MAX_SPARE
        && let Some(cache) = super::scheduler::page_spares()
    {
        cache.put(region);
    }
}

fn failed(size: usize) -> ! {
    std::alloc::handle_alloc_error(
        Layout::from_size_align(size, super::ALIGN).expect("checked object layout"),
    )
}

#[cfg(all(unix, not(miri)))]
fn map(size: usize) -> *mut u8 {
    // SAFETY: a fresh anonymous mapping is writable and page aligned. The kernel
    // rounds the checked nonzero length to pages; no fixed address is requested.
    let memory = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        )
    };
    if memory == libc::MAP_FAILED {
        failed(size);
    }
    memory.cast()
}

#[cfg(all(unix, not(miri)))]
unsafe fn unmap(memory: *mut u8, size: usize) {
    // SAFETY: the caller supplies the original mapping and requested length,
    // after every owned value has been released. The kernel rounds the length.
    let result = unsafe { libc::munmap(memory.cast(), size) };
    debug_assert_eq!(result, 0);
}

#[cfg(all(windows, not(miri)))]
fn map(size: usize) -> *mut u8 {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc,
    };
    // SAFETY: the null address requests a fresh page-aligned writable region.
    let memory =
        unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
    if memory.is_null() {
        failed(size);
    }
    memory.cast()
}

#[cfg(all(windows, not(miri)))]
unsafe fn unmap(memory: *mut u8, _size: usize) {
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
    // SAFETY: the original reservation is exclusively owned and no longer live.
    let result = unsafe { VirtualFree(memory.cast(), 0, MEM_RELEASE) };
    debug_assert_ne!(result, 0);
}

#[cfg(any(miri, not(any(unix, windows))))]
fn map(size: usize) -> *mut u8 {
    let layout = Layout::from_size_align(size, 64).expect("checked object layout");
    // SAFETY: the object layout was checked before this allocation request.
    let memory = unsafe { std::alloc::alloc(layout) };
    if memory.is_null() {
        failed(size);
    }
    memory
}

#[cfg(any(miri, not(any(unix, windows))))]
unsafe fn unmap(memory: *mut u8, size: usize) {
    let layout = Layout::from_size_align(size, 64).expect("checked object layout");
    // SAFETY: this matches the layout and pointer used by allocate on this host.
    unsafe { std::alloc::dealloc(memory, layout) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(size: usize) {
        let memory = super::super::system_alloc(size);
        // SAFETY: system_alloc gives exactly size writable bytes. All reads stay
        // within that region and it is released only after the last access.
        unsafe {
            for i in 0..size {
                memory.add(i).write((i % 251) as u8);
            }
            for i in 0..size {
                assert_eq!(memory.add(i).read(), (i % 251) as u8);
            }
            if size >= THRESHOLD {
                assert_eq!(memory.add(super::super::ARRAY_ELEMS_OFFSET).addr() % 64, 0);
            }
            super::super::system_dealloc(memory, size);
        }
    }

    #[test]
    fn below_the_mapping_threshold_uses_valid_storage() {
        round_trip(THRESHOLD - 1);
    }

    #[test]
    fn the_mapping_threshold_has_a_complete_aligned_payload() {
        round_trip(THRESHOLD);
    }

    #[test]
    fn a_partial_final_page_preserves_all_requested_bytes() {
        round_trip(THRESHOLD + 137);
    }

    #[test]
    fn a_small_mapping_includes_its_alignment_prefix_in_the_class() {
        assert_eq!(reservation_size(THRESHOLD), Some(THRESHOLD + STEP));
    }

    #[test]
    fn the_last_payload_byte_can_fill_a_class() {
        let size = THRESHOLD + STEP - BIAS;
        assert_eq!(reservation_size(size), Some(THRESHOLD + STEP));
        round_trip(size);
    }

    #[test]
    fn an_extra_byte_requires_another_class() {
        let size = THRESHOLD + STEP - BIAS + 1;
        assert_eq!(reservation_size(size), Some(THRESHOLD + 2 * STEP));
        round_trip(size);
    }

    #[test]
    fn larger_mappings_keep_exact_reservations() {
        let size = MAX_SPARE - BIAS + 1;
        assert_eq!(reservation_size(size), Some(MAX_SPARE + 1));
        round_trip(size);
    }

    #[test]
    fn cache_slots_preserve_capacity_and_exclusive_ownership() {
        let cache = Spares::default();
        let mapped = MAX_SPARE;
        let region = || {
            let base = map(mapped);
            crate::allocation_stats::acquire(crate::allocation_stats::Kind::Mapped, mapped);
            Mapping { base, size: mapped }
        };
        let first = region();
        let second = region();
        let mut expected = [first.base, second.base];
        cache.put(first);
        cache.put(second);
        cache.put(region());
        assert!(cache.take(mapped - 2 * STEP).is_none());
        let a = cache.take(mapped).unwrap();
        let b = cache.take(mapped - STEP).unwrap();
        assert_eq!(b.size, mapped);
        assert!(cache.take(mapped).is_none());
        let mut actual = [a.base, b.base];
        expected.sort();
        actual.sort();
        assert_eq!(actual, expected);
        cache.put(a);
        cache.put(b);
        cache.trim();
        assert!(cache.take(mapped).is_none());
    }

    #[test]
    fn reservation_checks_the_prefix_and_alignment_limit() {
        let limit = super::super::MAX_ALLOCATION_SIZE & !63;
        assert_eq!(reservation_size(limit - BIAS), Some(limit));
        assert_eq!(reservation_size(limit - BIAS + 1), None);
        assert_eq!(reservation_size(usize::MAX), None);
    }

    struct Owned {
        pointer: *mut u8,
        size: usize,
    }
    // SAFETY: this wrapper transfers exclusive ownership; it exposes no concurrent
    // access and its receiver releases the allocation after reading it.
    unsafe impl Send for Owned {}

    #[test]
    fn a_mapping_can_be_released_by_another_thread() {
        let block = std::thread::spawn(|| {
            let size = THRESHOLD * 2 + 7;
            let pointer = allocate(size);
            // SAFETY: the fresh mapping is exclusively owned by this thread.
            unsafe {
                pointer.write(17);
                pointer.add(size - 1).write(29);
            }
            Owned { pointer, size }
        })
        .join()
        .unwrap();
        // SAFETY: join transferred the sole allocation owner to this thread.
        unsafe {
            assert_eq!(block.pointer.read(), 17);
            assert_eq!(block.pointer.add(block.size - 1).read(), 29);
            release(block.pointer, block.size);
        }
    }
}
