//! Linux can protect the low page of a stack without splitting the writable
//! address range into separate mappings. Each task still owns its reservation.

use std::io;
use std::sync::OnceLock;

use corosensei::stack::{
    DefaultStack, MIN_STACK_SIZE, STACK_ALIGNMENT, Stack, StackPointer,
    valgrind::ValgrindStackRegistration,
};

// Linux UAPI since 6.13. The pinned libc crate predates these constants.
const MADV_GUARD_INSTALL: libc::c_int = 102;

fn page_size() -> Option<usize> {
    static PAGE: OnceLock<Option<usize>> = OnceLock::new();
    *PAGE.get_or_init(|| {
        // SAFETY: a zero-length madvise is the kernel's feature probe.
        if unsafe { libc::madvise(std::ptr::null_mut(), 0, MADV_GUARD_INSTALL) } != 0 {
            return None;
        }
        // SAFETY: sysconf reads only this process's page size.
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
        (page.is_power_of_two() && page >= STACK_ALIGNMENT).then_some(page)
    })
}

struct Mapping {
    start: usize,
    len: usize,
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: the mapping is exclusively owned, and no task or debugger
        // registration still uses the stack. Adjacent stacks own disjoint pages.
        let status = unsafe { libc::munmap(self.start as *mut _, self.len) };
        debug_assert_eq!(status, 0);
    }
}

enum Pages {
    Ordinary(DefaultStack),
    Guarded {
        // Field order unregisters the stack before unmapping it.
        _registration: ValgrindStackRegistration,
        mapping: Mapping,
    },
}

pub(super) struct TaskStack(Pages);

impl TaskStack {
    pub(super) fn new(size: usize) -> io::Result<Self> {
        Self::allocate(size, true)
    }

    fn allocate(size: usize, enabled: bool) -> io::Result<Self> {
        if enabled && let Some(stack) = Self::guarded(size) {
            return Ok(stack);
        }
        DefaultStack::new(size).map(|stack| Self(Pages::Ordinary(stack)))
    }

    fn guarded(size: usize) -> Option<Self> {
        let page = page_size()?;
        let usable = size.max(MIN_STACK_SIZE).checked_next_multiple_of(page)?;
        let len = usable.checked_add(page)?;
        // SAFETY: anonymous private pages, no fixed address or borrowed fd.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        let mapping = Mapping { start: ptr as usize, len };
        if ptr.is_null() || mapping.start.checked_add(len).is_none() {
            return None;
        }
        // SAFETY: the first page is inside our fresh, unexposed range.
        // A failed installation discards the entire mapping. A stack must
        // never reach corosensei with a writable low guard.
        if unsafe { libc::madvise(ptr, page, MADV_GUARD_INSTALL) } != 0 {
            return None;
        }
        Some(Self(Pages::Guarded {
            _registration: ValgrindStackRegistration::new(ptr.cast(), len),
            mapping,
        }))
    }
}

// SAFETY: the ordinary case delegates to corosensei. The owned private
// mapping has one inaccessible page at its lower end, followed by at least
// MIN_STACK_SIZE writable bytes. Both bounds are aligned to a page, which
// is a multiple of STACK_ALIGNMENT. No address changes during ownership.
unsafe impl Stack for TaskStack {
    fn base(&self) -> StackPointer {
        match &self.0 {
            Pages::Ordinary(stack) => stack.base(),
            Pages::Guarded { mapping, .. } => {
                StackPointer::new(mapping.start + mapping.len).unwrap()
            }
        }
    }

    fn limit(&self) -> StackPointer {
        match &self.0 {
            Pages::Ordinary(stack) => stack.limit(),
            Pages::Guarded { mapping, .. } => StackPointer::new(mapping.start).unwrap(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn writable(address: usize, page: usize) -> bool {
        // SAFETY: the kernel checks the supplied page. This does not
        // dereference a possibly inaccessible address in the test process.
        unsafe { libc::madvise(address as *mut _, page, libc::MADV_POPULATE_WRITE) == 0 }
    }

    #[test]
    fn unavailable_light_guards_keep_the_default_stack() {
        let stack = TaskStack::allocate(1 << 20, false).unwrap();
        assert!(matches!(stack.0, Pages::Ordinary(_)));
        assert!(stack.base().get() - stack.limit().get() > 1 << 20);
    }

    #[test]
    fn a_non_page_request_keeps_the_entire_usable_range() {
        let Some(page) = page_size() else { return };
        let size = MIN_STACK_SIZE + page + 1;
        let stack = TaskStack::new(size).unwrap();
        assert_eq!(stack.limit().get() % STACK_ALIGNMENT, 0);
        assert_eq!(stack.base().get() % STACK_ALIGNMENT, 0);
        assert_eq!(stack.base().get() - stack.limit().get(), size.next_multiple_of(page) + page);
    }

    #[test]
    fn the_guard_survives_an_adjacent_stack_drop() {
        let Some(page) = page_size() else { return };
        let first = TaskStack::new(1 << 20).unwrap();
        let middle = TaskStack::new(1 << 20).unwrap();
        let last = TaskStack::new(1 << 20).unwrap();
        drop(middle);
        let check = |stack: &TaskStack| {
            if matches!(stack.0, Pages::Guarded { .. }) {
                assert!(writable(stack.limit().get() + page, page));
                assert!(writable(stack.base().get() - page, page));
                assert!(!writable(stack.limit().get(), page));
            }
        };
        check(&first);
        check(&last);
    }

    #[test]
    fn zero_requested_capacity_still_supports_a_coroutine() {
        let stack = TaskStack::new(0).unwrap();
        assert!(stack.base().get() - stack.limit().get() > MIN_STACK_SIZE);
    }
}
