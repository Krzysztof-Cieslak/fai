// The runtime manipulates raw tagged values, the heap and reference counts.
// Each unsafe block documents the invariants that justify the operation.
#![allow(unsafe_code)]

//! The Fai native runtime.
//!
//! A uniform Fai value is a single 64-bit word ([`Value`], an `i64`) using **LSB
//! pointer tagging**: an *immediate* has its low bit set (`payload << 1 | 1`);
//! a *boxed* value is an 8-aligned pointer (low bit clear). `Int` is immediate
//! when it fits 63 bits and boxed otherwise (preserving the full 64-bit range);
//! `Bool` and `Unit` are immediates; `String` and closures are always boxed.
//! The compiler also passes raw scalar values directly between typed entries.
//!
//! Compact data cells share one word between the reference count and shape
//! metadata. Extended objects have a count, [`Descriptor`] pointer and size.
//! [`fai_drop`] uses that layout to release children iteratively, keeping the
//! native stack bounded even for deeply nested values.
//! [`fai_dup`]/[`fai_drop`] are tag-checked, so immediates are no-ops and
//! polymorphic code reference-counts correctly with no type information.
//!
//! Heap memory comes from a size-class recycling allocator: a freed cell is kept
//! on a per-size, thread-local free list and handed back to the next same-size
//! allocation (turning the common alloc/free into a few pointer moves), with sizes
//! above a cap falling back to the system allocator.
//!
//! Generated code inlines the common reference-count work — a tag-check, then an
//! in-place increment (dup) or a decrement and zero-test (drop) — and only calls
//! out to the runtime to actually reclaim memory: [`fai_free`] for a childless
//! leaf, or [`fai_drop_dead`] for a variable-shape cell whose children the
//! descriptor identifies. [`fai_dup`]/[`fai_drop`] remain for the first-class
//! application path and as the fallback for values of unknown (polymorphic) type.
//!
//! First-class functions are closures `{ header, code, arity, env_count, env… }`.
//! [`fai_apply_n`] compares argument count with arity to handle saturated,
//! partial and over-applied calls. [`fai_apply_n_borrowed`] takes the same
//! owned arguments while the caller keeps the function alive.

use std::alloc::Layout;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::mem::MaybeUninit;
use std::sync::Mutex;
// `AtomicU64`/`Ordering`/`fence` back the *shared* (multi-threaded) reference-count
// path: an object marked shared across tasks has its count manipulated atomically.
// They are always compiled (the shared `fai_*` symbols exist in every runtime
// archive; the linker drops them from an executable that never references them, so
// a single-threaded program pays nothing).
use std::sync::atomic::{AtomicU64, Ordering, fence};
// The leak/allocation counters use `AtomicI64`, compiled in only under
// `debug_assertions` (a release build references it nowhere and must not carry an
// unused import); `Ordering` is shared with the reference-count path above.
#[cfg(any(debug_assertions, feature = "allocation-stats"))]
use std::sync::atomic::AtomicI64;

/// A Fai value: a tagged 64-bit word (see the crate docs).
pub type Value = i64;

/// Whether object/allocation accounting is present in this runtime build.
/// The explicit feature keeps normal release optimization and assertion settings.
pub const ALLOCATION_STATS_ENABLED: bool =
    cfg!(any(debug_assertions, feature = "allocation-stats"));

mod benchmark_stats;
mod layout;
pub use benchmark_stats::{fai_benchmark_begin, fai_benchmark_end};
pub use layout::fai_runtime_layout_v1;

// ---------------------------------------------------------------------------
// The SDK exports these offsets to the compiler for static data and field access.
// ---------------------------------------------------------------------------

/// Byte offset of the count/state word (also compact-data metadata) in a heap object.
pub const RC_OFFSET: usize = 0;
/// Byte offset of the descriptor pointer in an extended/non-data heap object.
pub const DESC_OFFSET: usize = 8;
/// Byte offset of the allocation size in an extended/non-data heap object.
pub const SIZE_OFFSET: usize = 16;
/// Size of the object header in bytes.
pub const HEADER_SIZE: usize = 24;

/// Byte offset of a boxed `Int`'s value.
pub const INT_VALUE_OFFSET: usize = HEADER_SIZE;

/// Byte offset of a boxed `Float`'s IEEE-754 bits.
pub const FLOAT_VALUE_OFFSET: usize = HEADER_SIZE;

/// Byte offset of an extended data value's constructor tag.
pub const DATA_TAG_OFFSET: usize = HEADER_SIZE;
/// Byte offset of an extended data value's first field.
pub const DATA_FIELDS_OFFSET: usize = HEADER_SIZE + 8;

/// Byte offset of a `String`'s byte length. A borrowing slice
/// ([`KIND_STRING_SLICE`]) stores its byte length at the same offset, so reading a
/// string's length is uniform across the inline and slice representations.
pub const STRING_LEN_OFFSET: usize = HEADER_SIZE;
/// Byte offset of an *inline* `String`'s first content byte.
pub const STRING_BYTES_OFFSET: usize = HEADER_SIZE + 8;
/// Storage for a short decimal String whose only reader cannot retain it.
pub const DECIMAL_SLOT_BYTES: usize = 96;
/// Space for the two literals after reserving the header and signed decimal.
pub const DECIMAL_LITERAL_BYTES: usize = DECIMAL_SLOT_BYTES - STRING_BYTES_OFFSET - 20;

/// Byte offset of a string slice's base (the inline `String` it views; a slice
/// always points at an inline base, never another slice).
pub const SLICE_BASE_OFFSET: usize = HEADER_SIZE + 8;
/// Byte offset of a string slice's start, in bytes into the base's content.
pub const SLICE_OFFSET_OFFSET: usize = HEADER_SIZE + 16;

/// Byte offset of an `Array`'s element count (the live length).
pub const ARRAY_LEN_OFFSET: usize = HEADER_SIZE;
/// Byte offset of an `Array`'s first element slot. Capacity is derived from the
/// object's allocation size (`(size - ARRAY_ELEMS_OFFSET) / 8`), so only slots
/// `0..length` are ever live; the rest is spare capacity for in-place growth.
pub const ARRAY_ELEMS_OFFSET: usize = HEADER_SIZE + 8;

/// Largest array capacity whose complete aligned allocation fits Rust's layout
/// and pointer-offset limits. Shared with generated array-allocation guards.
pub const MAX_ARRAY_CAPACITY: usize = (MAX_ALLOCATION_SIZE - ARRAY_ELEMS_OFFSET) / 8;

/// Byte offset of a closure's code pointer.
pub const CLOSURE_CODE_OFFSET: usize = HEADER_SIZE;
/// Byte offset of a closure's arity.
pub const CLOSURE_ARITY_OFFSET: usize = HEADER_SIZE + 8;
/// Byte offset of a closure's captured-slot count.
pub const CLOSURE_ENV_COUNT_OFFSET: usize = HEADER_SIZE + 16;
/// Byte offset of a closure's first captured slot.
pub const CLOSURE_ENV_OFFSET: usize = HEADER_SIZE + 24;

/// Byte offset of a partial application's target function.
pub const PAP_FUNC_OFFSET: usize = HEADER_SIZE;
/// Byte offset of a partial application's stored-argument count.
pub const PAP_NARGS_OFFSET: usize = HEADER_SIZE + 8;
/// Byte offset of a partial application's first stored argument.
pub const PAP_ARGS_OFFSET: usize = HEADER_SIZE + 16;

/// The state marker for statically emitted, immortal objects such as strings and
/// top-level closures. Their reference-count operations are no-ops. Every
/// uniform slot of an immortal data cell is immediate or itself immortal.
pub const IMMORTAL_RC: u64 = 1 << 38;

/// The marker bit in an object's reference-count word meaning the object is
/// **shared across tasks** (multi-threaded): its count lives in the low bits and
/// is manipulated atomically. Testing the two state bits directly distinguishes
/// local counts, shared counts and immortal values independently of compact
/// metadata in the same word. A shared object is produced
/// only by [`fai_mark_shared`] when a value crosses a task boundary. The count
/// overflow guard keeps real counts below the state and metadata bits.
pub const MT_FLAG: u64 = 1 << 39;

/// Count and sharing/immortality bits, excluding compact data metadata.
pub const RC_STATE_MASK: u64 = (1 << 40) - 1;
/// Maximum ordinary reference count. The spare range prevents concurrent
/// increments from reaching flag/metadata bits before overflow is reported.
pub const MAX_REFCOUNT: u64 = 1 << 37;

/// The count portion, excluding sharing, immortality, and compact metadata.
const MT_COUNT_MASK: u64 = IMMORTAL_RC - 1;

/// The canonical immediate used for `Unit` and the `Runtime` capability value
/// (payload 0, tagged). Distinct types are segregated by the type checker, so the
/// shared encoding is harmless.
pub const FAI_UNIT: Value = 1;

/// The alignment of every heap object (all fields are 64-bit).
const ALIGN: usize = 8;

/// Largest aligned allocation supported by `Layout` and pointer arithmetic.
const MAX_ALLOCATION_SIZE: usize = (isize::MAX as usize) & !(ALIGN - 1);

/// Computes an aligned buffer size without wrapping its header, payload, or
/// alignment padding. No allocation is attempted until this succeeds.
fn checked_buffer_size(header: usize, count: usize, element_size: usize) -> Option<usize> {
    let bytes = header.checked_add(count.checked_mul(element_size)?)?;
    let size = bytes.checked_add(ALIGN - 1)? & !(ALIGN - 1);
    (HEADER_SIZE..=MAX_ALLOCATION_SIZE).contains(&size).then_some(size)
}

// ---------------------------------------------------------------------------
// Heap header & descriptors.
// ---------------------------------------------------------------------------

/// A heap-type descriptor: a static record identifying a boxed value's kind.
/// Referenced by address from extended/non-data headers (and static objects, from
/// generated code). A value's kind is recovered from the descriptor's [`kind`]
/// tag (not its address), so generated code may emit *per-shape* data descriptors
/// — each carrying a [`scalar_bitmap`] of which data slots hold an unboxed `f64`
/// rather than a uniform word — without breaking kind dispatch. [`fai_drop`]
/// uses the kind and bitmap to identify reference-counted children.
///
/// [`kind`]: Descriptor::kind
/// [`scalar_bitmap`]: Descriptor::scalar_bitmap
#[repr(C)]
pub struct Descriptor {
    /// The object kind (`KIND_*`), the discriminant used to recover a value's
    /// representation. Compared by value, so distinct descriptors of the same kind
    /// (e.g. per-shape data descriptors) dispatch identically.
    pub kind: u64,
    /// For a `KIND_DATA` descriptor, the set of field slots stored as a raw,
    /// unboxed `f64` (bit `i` set ⇒ slot `i` is a scalar float, carrying no
    /// reference count): generic walkers skip these in reference counting and
    /// compare them as floats. Zero for every other kind and for data cells with
    /// no scalar fields (the shared [`FAI_DATA_DESC`]).
    pub scalar_bitmap: u64,
    /// A human-readable kind name (used in leak/debug reporting). A raw pointer +
    /// length rather than a `&'static str` so a generated descriptor may leave it
    /// null (it is never dereferenced by runtime logic).
    pub name_ptr: *const u8,
    /// The length of [`name_ptr`](Descriptor::name_ptr).
    pub name_len: usize,
}

// SAFETY: a `Descriptor` is immutable (all fields written once at definition) and
// its `name_ptr` points either to a `'static` string or is null; it carries no
// interior mutability, so sharing it across threads is sound.
unsafe impl Sync for Descriptor {}

/// `String` objects (leaf: inline bytes, no children).
pub const KIND_STRING: u64 = 0;
/// Boxed (overflowed) `Int` objects (leaf).
pub const KIND_INT: u64 = 1;
/// Boxed `Float` objects (leaf).
pub const KIND_FLOAT: u64 = 2;
/// Closures (children: the captured environment slots).
pub const KIND_CLOSURE: u64 = 3;
/// Partial applications (children: the target plus stored args).
pub const KIND_PAP: u64 = 4;
/// Data values — constructors, records, and tuples (children: the non-scalar
/// fields, per the descriptor's [`Descriptor::scalar_bitmap`]).
pub const KIND_DATA: u64 = 5;
/// Contiguous arrays (children: the boxed element slots).
pub const KIND_ARRAY: u64 = 6;
/// A borrowing substring view (child: the inline base `String` it slices).
pub const KIND_STRING_SLICE: u64 = 7;
/// The niche `Option`'s `None` sentinel (a single immortal object; a leaf with no
/// children). A Scheme-B niche `Option` represents `None` as the shared sentinel
/// and `Some x` as `x`, so the sentinel's distinct kind keeps `None` unequal to —
/// and ordered before — any `Some` payload in the generic equality/ordering walks.
pub const KIND_NONE: u64 = 8;
/// Stack-allocated closures: same layout and children as [`KIND_CLOSURE`], but the
/// cell lives in its creating stack frame, so when its reference count reaches
/// zero its captures are released yet the cell itself is **not** freed (the frame
/// reclaims it on return). Only emitted for a closure escape analysis proves does
/// not outlive its frame.
pub const KIND_STACK_CLOSURE: u64 = 9;
/// Stack-allocated partial applications: the [`KIND_PAP`] peer of
/// [`KIND_STACK_CLOSURE`] — same layout and children, but the cell lives in its
/// creating frame and is not freed when its reference count reaches zero.
pub const KIND_STACK_PAP: u64 = 10;
/// A spawned task's handle (the `Task 'a` value). A leaf to the Fai reference-count
/// walk: its single slot holds a raw `Arc<Handle>` pointer, not a Fai child, so it
/// is freed by dropping the scheduler's reference to the handle.
pub const KIND_TASK: u64 = 11;
/// A channel handle (the `Channel 'a` value). Like [`KIND_TASK`]: its slot holds a
/// raw `Arc<Chan>` pointer dropped when the cell dies.
pub const KIND_CHANNEL: u64 = 12;
/// A nursery handle (the `Nursery` value, the structured-concurrency scope token).
/// Like [`KIND_TASK`]: its slot holds a raw `Arc` pointer dropped when the cell
/// dies.
pub const KIND_NURSERY: u64 = 13;
/// `Bytes` objects — an immutable contiguous binary byte buffer (leaf: inline
/// bytes, no children). Same layout as an inline [`KIND_STRING`] (length at
/// [`STRING_LEN_OFFSET`], bytes at [`STRING_BYTES_OFFSET`]) but a distinct kind, so
/// a binary buffer is never treated as a UTF-8 `String` and the two never compare
/// equal in a generic position. `Bytes` has no borrowing-slice form.
pub const KIND_BYTES: u64 = 14;
/// A network socket handle (a `Listener`/`Connection`/`UdpSocket` value). Like
/// [`KIND_TASK`]: its single slot holds a raw `Arc` pointer to reactor-side socket
/// state, dropped (closing the socket) when the cell dies.
pub const KIND_NET: u64 = 15;
/// An open file handle (a `Reader`/`Writer` value). Like [`KIND_TASK`]: its single
/// slot holds a raw `Arc` pointer to OS-side file state, dropped (closing the
/// file) when the cell dies.
pub const KIND_FILE: u64 = 16;
/// A TLS session handle (a `Tls` value). Like [`KIND_TASK`]: its single slot holds
/// a raw `Arc` pointer to a rustls connection, dropped when the cell dies.
pub const KIND_TLS: u64 = 17;
/// A SQLite session or cursor owning a native reference-counted resource.
pub const KIND_SQLITE: u64 = 18;
/// An explicitly owned terminal session.
pub const KIND_TERMINAL: u64 = 19;
/// A supervised process scope owning pipes, process groups and exit statuses.
pub const KIND_PROCESS: u64 = 20;
/// A pure compiled regex value with description-based equality and native scratch.
pub const KIND_REGEX: u64 = 21;
/// Pure immutable compression snapshot with bounded native state.
pub const KIND_COMPRESSION: u64 = 22;
/// Immutable ordered String pairs, backed by a list or validated UTF-8 ranges.
pub const KIND_TEXT_PAIRS: u64 = 23;

/// The two words following a list-backed text table's header are its source
/// list and this marker. Indexed tables carry a pointer or a positive count.
pub const TEXT_PAIRS_LIST_MARKER: Value = imm_int(0);

/// Byte offset of the raw `Arc` pointer inside a task, channel, or nursery handle
/// cell.
pub const HANDLE_PTR_OFFSET: usize = HEADER_SIZE;

/// Builds a runtime-static descriptor with no scalar fields.
const fn descriptor(kind: u64, name: &'static str) -> Descriptor {
    Descriptor { kind, scalar_bitmap: 0, name_ptr: name.as_ptr(), name_len: name.len() }
}

/// Descriptor for the niche `None` sentinel (a childless leaf).
static FAI_NONE_DESC: Descriptor = descriptor(KIND_NONE, "None");

/// A boxed heap object's fixed header, for the leaked sentinel object.
#[repr(C)]
struct ObjHeader {
    rc: u64,
    descriptor: *const Descriptor,
    size: u64,
}

/// A wrapper making the writable niche `None` sentinel static [`Sync`].
///
/// The header uses [`UnsafeCell`](std::cell::UnsafeCell) for writable static
/// storage. The sentinel's immortal count makes reference updates a no-op.
#[repr(transparent)]
pub struct NoneSentinel(std::cell::UnsafeCell<ObjHeader>);

// SAFETY: the sentinel's header is initialized once and never mutated. Its
// immortal count makes every reference-count operation a no-op; runtime count
// inspections use atomic loads even when multiple tasks access the sentinel.
unsafe impl Sync for NoneSentinel {}

/// The Scheme-B niche `None` value: a shared, immortal, childless object. A
/// Scheme-B niche `Option` represents `None` as this object's address and `Some x`
/// as `x`, so all `None`s are pointer-equal. Generated code references the symbol
/// directly (a relocatable address, no call) to build a `None` and to test for it.
///
/// It is a writable process-static — not a heap allocation — so it neither counts
/// toward the live-object leak check nor is ever recycled, and its immortal count
/// means balanced dup/drop never reclaim it.
#[unsafe(no_mangle)]
pub static FAI_NONE_VALUE: NoneSentinel = NoneSentinel(std::cell::UnsafeCell::new(ObjHeader {
    rc: IMMORTAL_RC,
    descriptor: &raw const FAI_NONE_DESC,
    size: HEADER_SIZE as u64,
}));

/// The address of the niche `None` sentinel ([`FAI_NONE_VALUE`]). Generated code
/// references the symbol directly; this is for the runtime's own conversions.
#[unsafe(no_mangle)]
pub extern "C" fn fai_none_value() -> Value {
    FAI_NONE_VALUE.0.get() as usize as Value
}

/// Descriptor for `String` objects (leaf: inline bytes, no children).
#[unsafe(no_mangle)]
pub static FAI_STRING_DESC: Descriptor = descriptor(KIND_STRING, "String");

/// Inline String whose initialized bytes are proven ASCII. It has the same kind
/// and layout as any String; the distinct immutable descriptor carries the fact.
#[unsafe(no_mangle)]
pub static FAI_ASCII_STRING_DESC: Descriptor = descriptor(KIND_STRING, "AsciiString");

/// Descriptor for string slices — a borrowing substring view (one child: the
/// inline base `String` it views).
#[unsafe(no_mangle)]
pub static FAI_STRING_SLICE_DESC: Descriptor = descriptor(KIND_STRING_SLICE, "StringSlice");

/// Descriptor for `Bytes` objects (leaf: inline bytes, no children).
#[unsafe(no_mangle)]
pub static FAI_BYTES_DESC: Descriptor = descriptor(KIND_BYTES, "Bytes");

#[repr(C)]
struct EmptyBytes {
    header: ObjHeader,
    length: u64,
}

struct EmptyBytesCell(std::cell::UnsafeCell<EmptyBytes>);

// SAFETY: the immutable empty buffer has an immortal count. Count inspections are
// atomic, reference-count operations do not write, and mutation requires rc = 1.
unsafe impl Sync for EmptyBytesCell {}

static EMPTY_BYTES: EmptyBytesCell = EmptyBytesCell(std::cell::UnsafeCell::new(EmptyBytes {
    header: ObjHeader {
        rc: IMMORTAL_RC,
        descriptor: &raw const FAI_BYTES_DESC,
        size: STRING_BYTES_OFFSET as u64,
    },
    length: 0,
}));

/// Descriptor for a network socket handle (its slot owns a raw `Arc` to reactor
/// socket state, released by `free_obj`).
#[unsafe(no_mangle)]
pub static FAI_NET_DESC: Descriptor = descriptor(KIND_NET, "Net");

/// Descriptor for an open file handle (its slot owns a raw `Arc` to OS file state,
/// released by `free_obj`).
#[unsafe(no_mangle)]
pub static FAI_FILE_DESC: Descriptor = descriptor(KIND_FILE, "File");

/// Descriptor for a TLS session handle (its slot owns a raw `Arc` to a rustls
/// connection, released by `free_obj`).
#[unsafe(no_mangle)]
pub static FAI_TLS_DESC: Descriptor = descriptor(KIND_TLS, "Tls");

/// Descriptor for SQLite session and cursor handles.
#[unsafe(no_mangle)]
pub static FAI_SQLITE_DESC: Descriptor = descriptor(KIND_SQLITE, "Sqlite");
/// Descriptor for scoped terminal ownership.
#[unsafe(no_mangle)]
pub static FAI_TERMINAL_DESC: Descriptor = descriptor(KIND_TERMINAL, "Terminal");
/// Descriptor for supervised native processes.
#[unsafe(no_mangle)]
pub static FAI_PROCESS_DESC: Descriptor = descriptor(KIND_PROCESS, "Process");
/// Descriptor for compiled regex programs, released at final drop.
#[unsafe(no_mangle)]
pub static FAI_REGEX_DESC: Descriptor = descriptor(KIND_REGEX, "Regex");
/// Descriptor for compression snapshots, released at final drop.
#[unsafe(no_mangle)]
pub static FAI_COMPRESSION_DESC: Descriptor = descriptor(KIND_COMPRESSION, "Compression");
/// Descriptor for text-pair storage, whose two slots own ordinary Fai children.
#[unsafe(no_mangle)]
pub static FAI_TEXT_PAIRS_DESC: Descriptor = descriptor(KIND_TEXT_PAIRS, "TextPairs");

/// Descriptor for boxed (overflowed) `Int` objects (leaf).
#[unsafe(no_mangle)]
pub static FAI_INT_DESC: Descriptor = descriptor(KIND_INT, "Int");

/// Descriptor for closures (children: the captured environment slots).
#[unsafe(no_mangle)]
pub static FAI_CLOSURE_DESC: Descriptor = descriptor(KIND_CLOSURE, "Closure");

/// Descriptor for stack-allocated closures (children: the captured environment
/// slots, as for [`FAI_CLOSURE_DESC`]). Distinguished only so the dead-cell path
/// releases the captures without freeing the cell (it lives in a stack frame).
#[unsafe(no_mangle)]
pub static FAI_STACK_CLOSURE_DESC: Descriptor = descriptor(KIND_STACK_CLOSURE, "StackClosure");

/// Descriptor for partial applications (children: the target plus stored args).
#[unsafe(no_mangle)]
pub static FAI_PAP_DESC: Descriptor = descriptor(KIND_PAP, "Pap");

/// Descriptor for stack-allocated partial applications (children as for
/// [`FAI_PAP_DESC`]). Distinguished only so the dead-cell path releases the
/// children without freeing the cell (it lives in a stack frame).
#[unsafe(no_mangle)]
pub static FAI_STACK_PAP_DESC: Descriptor = descriptor(KIND_STACK_PAP, "StackPap");

/// Descriptor for boxed `Float` objects (leaf).
#[unsafe(no_mangle)]
pub static FAI_FLOAT_DESC: Descriptor = descriptor(KIND_FLOAT, "Float");

/// Descriptor for task handles (a leaf to the Fai child scan; its `Arc` slot is
/// released by the scheduler when the cell dies).
#[unsafe(no_mangle)]
pub static FAI_TASK_DESC: Descriptor = descriptor(KIND_TASK, "Task");

/// Descriptor for channel handles (peer of [`FAI_TASK_DESC`]).
#[unsafe(no_mangle)]
pub static FAI_CHANNEL_DESC: Descriptor = descriptor(KIND_CHANNEL, "Channel");

/// Descriptor for nursery handles (peer of [`FAI_TASK_DESC`]).
#[unsafe(no_mangle)]
pub static FAI_NURSERY_DESC: Descriptor = descriptor(KIND_NURSERY, "Nursery");

/// Descriptor for data values with no scalar fields — the shared descriptor for
/// every constructor, record, and tuple whose slots are all uniform words. Cells
/// with one or more unboxed `f64` fields instead point at a per-shape descriptor
/// (generated, or runtime-interned) carrying the scalar bitmap; the field count is
/// always derived from the object's size.
#[unsafe(no_mangle)]
pub static FAI_DATA_DESC: Descriptor = descriptor(KIND_DATA, "Data");

/// The kind tag of the descriptor at `desc`.
///
/// # Safety
/// `desc` must point to a valid [`Descriptor`].
#[inline]
unsafe fn desc_kind(desc: *const Descriptor) -> u64 {
    // SAFETY: the caller guarantees `desc` is a valid descriptor pointer.
    unsafe { (*desc).kind }
}

/// The scalar-slot bitmap of the descriptor at `desc` (zero for any kind without
/// unboxed `f64` fields). Bit `i` set ⇒ data slot `i` holds a raw `f64`.
///
/// # Safety
/// `desc` must point to a valid [`Descriptor`].
#[inline]
unsafe fn desc_scalar_bitmap(desc: *const Descriptor) -> u64 {
    // SAFETY: the caller guarantees `desc` is a valid descriptor pointer.
    unsafe { (*desc).scalar_bitmap }
}

/// The descriptor of a live extended/non-data object.
///
/// # Safety
/// `p` must point to a valid live object without compact data metadata.
#[inline]
unsafe fn obj_descriptor(p: *const u8) -> *const Descriptor {
    // SAFETY: inspecting the initialized header also detects accidental use of
    // this descriptor-only accessor on a compact cell.
    debug_assert_eq!(unsafe { header_word(p) } & COMPACT_DATA, 0);
    // SAFETY: a live object stores its descriptor pointer at `DESC_OFFSET`.
    unsafe { read_ptr(p, DESC_OFFSET).cast::<Descriptor>() }
}

/// Descriptor for `Array` objects — a contiguous, growable sequence (children:
/// the live element slots `0..length`). Capacity beyond `length` is spare and
/// uninitialized, so the child scan and structural ops touch only `0..length`.
#[unsafe(no_mangle)]
pub static FAI_ARRAY_DESC: Descriptor = descriptor(KIND_ARRAY, "Array");

/// The whole-array marker — stored in an `Array` descriptor's `scalar_bitmap` —
/// meaning every element slot holds a raw, unboxed `f64` rather than a boxed
/// pointer. An array's elements are uniform, so unlike a `KIND_DATA` per-slot
/// bitmap a single non-zero flag covers the whole buffer.
pub const ARRAY_SCALAR_FLOAT: u64 = u64::MAX;

/// Descriptor for an `Array Float` whose elements are stored as raw, unboxed
/// `f64`s — a reference-counting leaf (an `f64` carries no count). Self-tagging:
/// an array is born with the plain [`FAI_ARRAY_DESC`] and **upgraded** to this on
/// its first float `push` (the generic runtime path detects the boxed-float value;
/// concretely typed code stamps it directly), so generic construction needs no
/// evidence plumbing. An empty `Array Float` keeps the plain descriptor — it has
/// no elements to misread. Shares `KIND_ARRAY` with the boxed descriptor so the
/// "same type ⇒ same kind" invariant the structural equality/ordering walks rely
/// on holds for empty vs non-empty float arrays alike; the `scalar_bitmap` flag is
/// what distinguishes raw-`f64` storage.
#[unsafe(no_mangle)]
pub static FAI_FLOAT_ARRAY_DESC: Descriptor = Descriptor {
    kind: KIND_ARRAY,
    scalar_bitmap: ARRAY_SCALAR_FLOAT,
    name_ptr: "Array".as_ptr(),
    name_len: "Array".len(),
};

/// Whether data slot `index` of the cell at `p` holds an unboxed `f64` (per its
/// descriptor's scalar bitmap). Slots at index ≥ 64 are always uniform (the bitmap
/// caps at 64; wider cells fall back to all-uniform at construction).
///
/// # Safety
/// `p` must point to a valid live data object.
#[inline]
unsafe fn slot_is_scalar(p: *const u8, index: usize) -> bool {
    if index >= 64 {
        return false;
    }
    // SAFETY: `p` is a live data object with a valid descriptor.
    let bitmap = unsafe { data_scalars(p) };
    bitmap & (1u64 << index) != 0
}

/// Whether the array object at `p` stores its elements as raw, unboxed `f64`s
/// (it carries [`FAI_FLOAT_ARRAY_DESC`]). Only meaningful for a non-empty array:
/// an empty `Array Float` keeps the plain descriptor, but it has no element slots
/// to interpret, so every walker's element loop is empty for it regardless.
///
/// # Safety
/// `p` must point to a valid live `Array` object.
#[inline]
unsafe fn array_obj_is_float(p: *const u8) -> bool {
    // SAFETY: `p` is a live array object with a valid descriptor.
    unsafe { desc_scalar_bitmap(obj_descriptor(p)) != 0 }
}

/// Whether `v` is a boxed `Float` (a `KIND_FLOAT` cell). Used by the generic
/// `push` to self-tag an `Array Float`: an `Array Float` only ever receives
/// floats, so a pushed boxed-float value identifies the array as float-element.
#[inline]
fn value_is_boxed_float(v: Value) -> bool {
    // SAFETY: only dereference `v`'s descriptor once it is known boxed.
    is_boxed(v) && unsafe { object_kind(as_obj(v)) == KIND_FLOAT }
}

/// The interned per-shape data descriptors, keyed by scalar bitmap. A
/// row-polymorphic record update whose result changes a field's float-ness needs a
/// descriptor for the new bitmap that no generated static provides; it is created
/// here once per bitmap and leaked (descriptors live for the process). Kind
/// dispatch is by `kind`, not address, so an interned descriptor and a generated
/// one with the same bitmap are interchangeable.
static INTERNED_DATA_DESCRIPTORS: Mutex<BTreeMap<u64, &'static Descriptor>> =
    Mutex::new(BTreeMap::new());

/// Returns a `KIND_DATA` descriptor with the given scalar bitmap: the shared
/// [`FAI_DATA_DESC`] when empty, else an interned per-shape descriptor.
fn intern_data_descriptor(scalar_bitmap: u64) -> *const Descriptor {
    if scalar_bitmap == 0 {
        return &raw const FAI_DATA_DESC;
    }
    let mut map = INTERNED_DATA_DESCRIPTORS.lock().expect("descriptor table");
    let desc = map.entry(scalar_bitmap).or_insert_with(|| {
        Box::leak(Box::new(Descriptor {
            kind: KIND_DATA,
            scalar_bitmap,
            name_ptr: std::ptr::null(),
            name_len: 0,
        }))
    });
    std::ptr::from_ref::<Descriptor>(desc)
}

// ---------------------------------------------------------------------------
// Tagging helpers.
// ---------------------------------------------------------------------------

/// Whether `v` is a boxed (heap) value rather than an immediate.
#[inline]
fn is_boxed(v: Value) -> bool {
    v & 1 == 0
}

/// Reinterprets a boxed value as a raw object pointer.
#[inline]
fn as_obj(v: Value) -> *mut u8 {
    debug_assert!(is_boxed(v));
    v as usize as *mut u8
}

/// Tags an object pointer as a boxed value.
#[inline]
fn from_obj(p: *mut u8) -> Value {
    p as usize as Value
}

/// Encodes a 63-bit-or-smaller integer as an immediate (`n << 1 | 1`).
#[inline]
const fn imm_int(n: i64) -> Value {
    (n << 1) | 1
}

/// Whether `n` fits the immediate (63-bit signed) range.
#[inline]
fn fits_immediate(n: i64) -> bool {
    ((n << 1) >> 1) == n
}

// ---------------------------------------------------------------------------
// Raw field access.
// ---------------------------------------------------------------------------

#[inline]
unsafe fn read_u64(obj: *const u8, off: usize) -> u64 {
    // SAFETY: callers pass a valid object pointer and an in-bounds offset.
    unsafe { obj.add(off).cast::<u64>().read() }
}

#[inline]
unsafe fn read_i64(obj: *const u8, off: usize) -> i64 {
    // SAFETY: as `read_u64`.
    unsafe { obj.add(off).cast::<i64>().read() }
}

#[inline]
unsafe fn read_ptr(obj: *const u8, off: usize) -> *const u8 {
    // SAFETY: as `read_u64`.
    unsafe { obj.add(off).cast::<*const u8>().read() }
}

#[inline]
unsafe fn write_u64(obj: *mut u8, off: usize, val: u64) {
    // SAFETY: callers pass a valid, writable object pointer and in-bounds offset.
    unsafe { obj.add(off).cast::<u64>().write(val) }
}

#[inline]
unsafe fn write_i64(obj: *mut u8, off: usize, val: i64) {
    // SAFETY: as `write_u64`.
    unsafe { obj.add(off).cast::<i64>().write(val) }
}

#[inline]
unsafe fn write_ptr(obj: *mut u8, off: usize, val: *const u8) {
    // SAFETY: as `write_u64`.
    unsafe { obj.add(off).cast::<*const u8>().write(val) }
}

// ---------------------------------------------------------------------------
// Reference-count state machine (single-threaded / shared / immortal).
// ---------------------------------------------------------------------------
//
// Every reference-count site funnels through `rc_inc`/`rc_dec_is_dead` so the
// three states (see `MT_FLAG`) are handled identically everywhere — the runtime's
// polymorphic/builtin paths therefore reference-count a value correctly whether or
// not it has crossed a task boundary. Concurrent programs delegate to these
// helpers; single-threaded generated code keeps its inline non-atomic operations.

/// The reference-count word of `p` viewed as an atomic.
///
/// # Safety
/// `p` is a live, 8-aligned object pointer. Published shared objects must only
/// access this word atomically; non-atomic stores require thread-local ownership
/// before publication or exclusive ownership after the final release/acquire.
#[inline]
unsafe fn rc_atomic<'a>(p: *mut u8) -> &'a AtomicU64 {
    // SAFETY: `p + RC_OFFSET` is an 8-aligned, valid `u64` for the object's life.
    unsafe { AtomicU64::from_ptr(p.add(RC_OFFSET).cast::<u64>()) }
}

/// Reads the state and count atomically before deciding which RC path to use.
/// Even a state inspection can race with a shared count's atomic updates, so it
/// cannot use an ordinary read. Relaxed ordering suffices: marking is published
/// by the task/channel hand-off, and final reclamation acquires in the decrement.
///
/// # Safety
/// `p` is live, with a reference keeping it allocated. A local count is confined
/// to its owning task. A synchronized channel hand-off can transfer that
/// exclusive ownership to a different task.
#[inline]
unsafe fn rc_load(p: *mut u8) -> u64 {
    // SAFETY: the live count is aligned; shared writes are atomic and local writes
    // cannot occur concurrently with this read.
    unsafe { header_word(p) & RC_STATE_MASK }
}

/// Increments the reference count of the live object `p`, in whatever state it is
/// in: a plain non-atomic add when single-threaded, an atomic add when shared, and
/// a no-op when immortal.
///
/// # Safety
/// `p` is a live object pointer.
#[inline]
unsafe fn rc_inc(p: *mut u8) {
    // SAFETY: `p` is live; its count word is in bounds.
    unsafe {
        let header = header_word(p);
        if header & MT_FLAG != 0 {
            let previous = rc_atomic(p).fetch_add(1, Ordering::Relaxed);
            if previous & MT_COUNT_MASK >= MAX_REFCOUNT {
                fai_panic("reference count exceeds supported range");
            }
        } else if header & IMMORTAL_RC == 0 {
            if header & MT_COUNT_MASK >= MAX_REFCOUNT {
                fai_panic("reference count exceeds supported range");
            }
            write_u64(p, RC_OFFSET, header + 1);
        }
        // Otherwise immortal: reference counting is a no-op.
    }
}

/// Decrements the reference count of the live object `p`, returning whether this
/// was its last reference (so the caller must release its children and reclaim
/// it). A plain non-atomic subtract when single-threaded; an atomic
/// release-decrement with an acquire fence on the last reference when shared (the
/// `Arc` discipline); always `false` when immortal.
///
/// # Safety
/// `p` is a live object pointer.
#[inline]
unsafe fn rc_dec_is_dead(p: *mut u8) -> bool {
    // SAFETY: `p` is live; its count word is in bounds.
    unsafe {
        let header = header_word(p);
        if header & (MT_FLAG | IMMORTAL_RC) == 0 {
            debug_assert_ne!(header & MT_COUNT_MASK, 0);
            let next = header - 1;
            write_u64(p, RC_OFFSET, next);
            next & RC_STATE_MASK == 0
        } else if header & MT_FLAG != 0 {
            // The decrement publishes this task's writes (`Release`); the task that
            // observes the count hit zero acquires them before reclaiming.
            let prev = rc_atomic(p).fetch_sub(1, Ordering::Release);
            if prev & MT_COUNT_MASK == 1 {
                fence(Ordering::Acquire);
                true
            } else {
                false
            }
        } else {
            false // immortal
        }
    }
}

// ---------------------------------------------------------------------------
// Allocation & the live-object counter.
// ---------------------------------------------------------------------------
//
// Debug builds and the explicit allocation-stats feature account for Fai object
// storage. Ordinary release builds eliminate the counters. Instrumented release
// builds retain the normal optimizer and assertion settings, letting allocation
// diagnostics cover the same inline and runtime paths as deployed code.

/// The number of heap objects currently allocated (debug leak detection).
#[cfg(any(debug_assertions, feature = "allocation-stats"))]
static LIVE: AtomicI64 = AtomicI64::new(0);

#[cfg(any(debug_assertions, feature = "allocation-stats"))]
static LIVE_BYTES: AtomicI64 = AtomicI64::new(0);
#[cfg(any(debug_assertions, feature = "allocation-stats"))]
static PEAK_LIVE: AtomicI64 = AtomicI64::new(0);
#[cfg(any(debug_assertions, feature = "allocation-stats"))]
static PEAK_LIVE_BYTES: AtomicI64 = AtomicI64::new(0);

/// The cumulative number of heap allocations since the last reset. Unlike [`LIVE`]
/// it never decreases, so reuse (which writes in place rather than allocating) is
/// observable as allocations that did *not* happen.
#[cfg(any(debug_assertions, feature = "allocation-stats"))]
static ALLOCATIONS: AtomicI64 = AtomicI64::new(0);

#[cfg(any(debug_assertions, feature = "allocation-stats"))]
static ALLOCATED_BYTES: AtomicI64 = AtomicI64::new(0);

/// The cumulative number of times an array operation duplicated the whole buffer
/// because the array was *shared* (`rc != 1`) at the mutation point — the
/// uniqueness-loss copies in [`fai_array_set`]/[`fai_array_push`]. Distinct from
/// [`ALLOCATIONS`]: each such copy is a single `alloc_array` call (one allocation)
/// but does O(length) element work, so a per-element copy regression is invisible
/// to the allocation *count* yet shows up here as copies that scale with the
/// length. The expected, amortized capacity growth of a *unique* array is not a
/// copy and is not counted. Never decreases until reset.
#[cfg(any(debug_assertions, feature = "allocation-stats"))]
static ARRAY_COPIES: AtomicI64 = AtomicI64::new(0);

/// The cumulative number of times [`fai_string_concat`] duplicated the whole
/// left-operand buffer because it was *shared* (`rc != 1`) at the concatenation
/// point — the uniqueness-loss copies. Like [`ARRAY_COPIES`], distinct from
/// [`ALLOCATIONS`]: each such copy is a single allocation but does O(length)
/// byte work, so a per-step re-copy regression (the O(n²) string build) is
/// invisible to the allocation *count* yet shows up here as copies that scale
/// with the build. The amortized capacity growth of a *unique* builder (the
/// grow-and-double path) is not a uniqueness-loss copy and is not counted.
/// Never decreases until reset.
#[cfg(any(debug_assertions, feature = "allocation-stats"))]
static STRING_COPIES: AtomicI64 = AtomicI64::new(0);

/// The cumulative number of borrowing substring **views** created (the zero-copy
/// slice path in `substring`/`take`/`drop`/`split`), as opposed to the small
/// pieces those operations copy. Allocation *count* cannot distinguish a view from
/// a copy — both are one allocation — but a view is a small fixed-size header that
/// shares the base's bytes, where a copy allocates and writes the piece's bytes;
/// this counter is the observable signal that the borrowing path was taken. Never
/// decreases until reset.
#[cfg(any(debug_assertions, feature = "allocation-stats"))]
static STRING_VIEWS: AtomicI64 = AtomicI64::new(0);

/// The cumulative number of closure cells heap-allocated by [`fai_make_closure`].
/// A non-capturing lambda compiles to a shared immortal static closure and
/// allocates nothing, so this counter is the observable signal of the closures
/// that were heap-allocated rather than elided. Distinct from [`ALLOCATIONS`],
/// which counts every object kind; this isolates closure cells. Never decreases
/// until reset.
#[cfg(any(debug_assertions, feature = "allocation-stats"))]
static CLOSURE_ALLOCS: AtomicI64 = AtomicI64::new(0);

/// The cumulative number of partial-application cells heap-allocated by
/// [`make_pap`]. A non-escaping under-application builds its cell on the stack and
/// allocates nothing, so this isolates the partial applications that were
/// heap-allocated rather than elided. Never decreases until reset.
#[cfg(any(debug_assertions, feature = "allocation-stats"))]
static PAP_ALLOCS: AtomicI64 = AtomicI64::new(0);

/// Records one Fai object request when allocation accounting is enabled.
#[inline(always)]
fn note_alloc(size: usize) {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    {
        let live = LIVE.fetch_add(1, Ordering::Relaxed) + 1;
        let bytes = LIVE_BYTES.fetch_add(size as i64, Ordering::Relaxed) + size as i64;
        PEAK_LIVE.fetch_max(live, Ordering::Relaxed);
        PEAK_LIVE_BYTES.fetch_max(bytes, Ordering::Relaxed);
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        ALLOCATED_BYTES.fetch_add(size as i64, Ordering::Relaxed);
    }
    #[cfg(not(any(debug_assertions, feature = "allocation-stats")))]
    let _ = size;
}

/// Records one closure-cell allocation when allocation accounting is enabled.
#[inline(always)]
fn note_closure_alloc() {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    CLOSURE_ALLOCS.fetch_add(1, Ordering::Relaxed);
}

/// Records one partial-application allocation when accounting is enabled.
#[inline(always)]
fn note_pap_alloc() {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    PAP_ALLOCS.fetch_add(1, Ordering::Relaxed);
}

/// Records one shared-array buffer copy when allocation accounting is enabled.
#[inline(always)]
fn note_array_copy() {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    ARRAY_COPIES.fetch_add(1, Ordering::Relaxed);
}

/// Records one shared-string buffer copy when allocation accounting is enabled.
#[inline(always)]
fn note_string_copy() {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    STRING_COPIES.fetch_add(1, Ordering::Relaxed);
}

/// Records one borrowing substring view created (the zero-copy slice path).
/// Compiled to nothing when allocation accounting is disabled.
#[inline(always)]
fn note_string_view() {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    STRING_VIEWS.fetch_add(1, Ordering::Relaxed);
}

/// Records one object release when allocation accounting is enabled.
#[inline(always)]
fn note_free(size: usize) {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    {
        LIVE.fetch_sub(1, Ordering::Relaxed);
        LIVE_BYTES.fetch_sub(size as i64, Ordering::Relaxed);
    }
    #[cfg(not(any(debug_assertions, feature = "allocation-stats")))]
    let _ = size;
}

/// Records one heap allocation performed *inline* by generated code (the inlined
/// array-construction / push-grow fast path pops a pooled cell without calling the
/// runtime allocator), keeping the debug counters balanced with the eventual
/// release. Generated code emits this call only when allocation accounting is enabled.
#[unsafe(no_mangle)]
pub extern "C" fn fai_note_alloc(size: usize) {
    note_alloc(size);
}

/// Records one heap free performed *inline* by generated code (the inlined
/// push-grow fast path pushes the moved-out old buffer back onto its free list
/// without calling the runtime), the counter peer of [`fai_note_alloc`]. A no-op
/// when allocation accounting is disabled.
#[unsafe(no_mangle)]
pub extern "C" fn fai_note_free(size: usize) {
    note_free(size);
}

/// Returns the number of live heap objects (used by the leak check and tests).
/// Zero when allocation accounting is disabled.
#[must_use]
pub fn live_count() -> i64 {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    {
        LIVE.load(Ordering::Relaxed)
    }
    #[cfg(not(any(debug_assertions, feature = "allocation-stats")))]
    {
        0
    }
}

/// Live object storage in bytes, excluding the allocator's free cache. Zero in
/// uninstrumented builds. Used to check bounded auxiliary memory independently of RSS.
#[must_use]
pub fn live_bytes() -> i64 {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    {
        LIVE_BYTES.load(Ordering::Relaxed)
    }
    #[cfg(not(any(debug_assertions, feature = "allocation-stats")))]
    {
        0
    }
}

/// Maximum live object count since [`reset_allocations`]. Zero without accounting.
#[must_use]
pub fn peak_live_count() -> i64 {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    {
        PEAK_LIVE.load(Ordering::Relaxed)
    }
    #[cfg(not(any(debug_assertions, feature = "allocation-stats")))]
    {
        0
    }
}

/// Maximum live object bytes since [`reset_allocations`]. Includes both inline
/// native allocations and runtime fallbacks. Zero without accounting.
#[must_use]
pub fn peak_live_bytes() -> i64 {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    {
        PEAK_LIVE_BYTES.load(Ordering::Relaxed)
    }
    #[cfg(not(any(debug_assertions, feature = "allocation-stats")))]
    {
        0
    }
}

/// Returns the cumulative allocation count (used by reuse benchmarks and tests).
/// Zero when allocation accounting is disabled.
#[must_use]
pub fn allocations() -> i64 {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    {
        ALLOCATIONS.load(Ordering::Relaxed)
    }
    #[cfg(not(any(debug_assertions, feature = "allocation-stats")))]
    {
        0
    }
}

/// Cumulative Fai object-allocation bytes, including headers and pooled requests.
/// Reset/reuse construction adds no allocation. Slab backing is counted separately
/// by `allocation_stats`; host Rust temporaries and OS rounding are excluded.
#[must_use]
pub fn allocated_bytes() -> i64 {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    {
        ALLOCATED_BYTES.load(Ordering::Relaxed)
    }
    #[cfg(not(any(debug_assertions, feature = "allocation-stats")))]
    {
        0
    }
}

/// Returns the cumulative count of shared-array buffer copies (uniqueness-loss
/// duplications in `set`/`push`). Zero when allocation accounting is disabled.
#[must_use]
pub fn array_copies() -> i64 {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    {
        ARRAY_COPIES.load(Ordering::Relaxed)
    }
    #[cfg(not(any(debug_assertions, feature = "allocation-stats")))]
    {
        0
    }
}

/// Returns the cumulative count of shared-string buffer copies (uniqueness-loss
/// duplications in `fai_string_concat`). Zero when allocation accounting is disabled.
#[must_use]
pub fn string_copies() -> i64 {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    {
        STRING_COPIES.load(Ordering::Relaxed)
    }
    #[cfg(not(any(debug_assertions, feature = "allocation-stats")))]
    {
        0
    }
}

/// Returns the cumulative count of borrowing substring views created (the
/// zero-copy slice path). Zero when allocation accounting is disabled.
#[must_use]
pub fn string_views() -> i64 {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    {
        STRING_VIEWS.load(Ordering::Relaxed)
    }
    #[cfg(not(any(debug_assertions, feature = "allocation-stats")))]
    {
        0
    }
}

/// Returns the cumulative count of closure cells heap-allocated (a non-capturing
/// lambda elides its cell and is not counted). Zero when accounting is disabled.
#[must_use]
pub fn closure_allocations() -> i64 {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    {
        CLOSURE_ALLOCS.load(Ordering::Relaxed)
    }
    #[cfg(not(any(debug_assertions, feature = "allocation-stats")))]
    {
        0
    }
}

/// Returns the cumulative count of partial-application cells heap-allocated (a
/// non-escaping under-application stack-allocates and is not counted). Zero when
/// allocation accounting is disabled.
#[must_use]
pub fn pap_allocations() -> i64 {
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    {
        PAP_ALLOCS.load(Ordering::Relaxed)
    }
    #[cfg(not(any(debug_assertions, feature = "allocation-stats")))]
    {
        0
    }
}

/// Resets the cumulative allocation, array-copy, string-copy, string-view, and
/// closure-allocation counters and live/allocator-storage high-water marks.
/// Call when no other program is running. A no-op when accounting is disabled.
pub fn reset_allocations() {
    allocation_stats::reset_peak();
    #[cfg(any(debug_assertions, feature = "allocation-stats"))]
    {
        ALLOCATIONS.store(0, Ordering::Relaxed);
        ALLOCATED_BYTES.store(0, Ordering::Relaxed);
        ARRAY_COPIES.store(0, Ordering::Relaxed);
        STRING_COPIES.store(0, Ordering::Relaxed);
        STRING_VIEWS.store(0, Ordering::Relaxed);
        CLOSURE_ALLOCS.store(0, Ordering::Relaxed);
        PAP_ALLOCS.store(0, Ordering::Relaxed);
        PEAK_LIVE.store(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
        PEAK_LIVE_BYTES.store(LIVE_BYTES.load(Ordering::Relaxed), Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// Size-class recycling allocator.
// ---------------------------------------------------------------------------
//
// Most Fai objects are small fixed sizes (a cons cell 48 B, an `Int`/`Float` box
// 32 B), allocated and freed in bursts, so going to the system allocator for each
// one dominates allocation cost. Instead, a freed cell is kept on a per-size
// free list and handed back to the next same-size allocation, turning the common
// alloc/free into a few non-atomic pointer moves. Sizes above `MAX_POOLED_SIZE`
// (rare — large strings, wide records) bypass the pool and use the system
// allocator directly.
//
// The free lists are **thread-local** and need no synchronization: a cell enters
// the pool of the thread that frees it. Slab ownership keeps cells alive even
// after their allocating thread exits. The list is **intrusive** —
// a dead cell's own first word holds the next-free pointer — so pooling allocates
// nothing itself. Sizes are exact 8-byte classes (capacity equals the request for
// the 8-multiple sizes the runtime emits), so recycling carries no internal
// fragmentation. Fresh cells are issued in small batches from aligned slabs.
// Thread exit releases pooled cells and the unfinished slab cursor; a slab is
// unmapped after its final cell/cursor owner leaves.

/// The byte granularity of a size class. Every heap object is 8-aligned and a
/// multiple of 8 bytes, so each distinct size is its own class. Generated code
/// accesses the free-list head for a pooled `size`-byte cell at byte `size`
/// from the [`fai_pool_heads`] base, since `class * SIZE_STEP == size`.
pub const SIZE_STEP: usize = ALIGN;

/// The largest object served from the recycling pool. Generated code uses this
/// same cutoff and delegates larger allocations to the runtime.
pub const MAX_POOLED_SIZE: usize = 512;

/// The number of size-class free lists. Class `c` (`= size.div_ceil(8)`) holds
/// cells of capacity `c * SIZE_STEP`; the low classes below the minimum object
/// size are simply never used.
const NUM_CLASSES: usize = MAX_POOLED_SIZE / SIZE_STEP + 1;

/// The size class for an allocation of `size` bytes, or `None` if it exceeds
/// `MAX_POOLED_SIZE` (and so is not pooled). Class `c` serves any request with
/// `(c - 1) * 8 < size <= c * 8`; its cells have capacity `c * 8 >= size`, so a
/// recycled cell always fits. A cell's class is therefore stable across reuse,
/// which keeps its deallocation layout recoverable.
#[inline]
fn size_class(size: usize) -> Option<usize> {
    if size == 0 || size > MAX_POOLED_SIZE { None } else { Some(size.div_ceil(SIZE_STEP)) }
}

/// Per-thread size-class free lists. `heads[c]` is the most-recently-freed cell
/// of class `c` (an intrusive singly-linked stack threaded through each dead
/// cell's first word), or null when the class is empty.
struct Pool {
    heads: [Cell<*mut u8>; NUM_CLASSES],
    active: [Cell<*mut slab::Slab>; NUM_CLASSES],
    offsets: [Cell<usize>; NUM_CLASSES],
    reclaim_on_drop: Cell<bool>,
}

impl Pool {
    const fn new() -> Self {
        Pool {
            heads: [const { Cell::new(std::ptr::null_mut()) }; NUM_CLASSES],
            active: [const { Cell::new(std::ptr::null_mut()) }; NUM_CLASSES],
            offsets: [const { Cell::new(0) }; NUM_CLASSES],
            reclaim_on_drop: Cell::new(true),
        }
    }

    #[inline]
    fn take(&self, class: usize) -> *mut u8 {
        let head = self.heads[class].get();
        if head.is_null() {
            return self.refill(class);
        }
        // SAFETY: head is a free cell owned by this pool, with a valid link.
        let next = unsafe { head.cast::<*mut u8>().read() };
        self.heads[class].set(next);
        head
    }

    /// Refills an empty class from its unfinished slab. First use issues only
    /// eight cells; sustained demand uses batches of 64 without touching the
    /// entire mapping in advance. Kept out of line so cached allocations avoid
    /// the refill path's call frame and register saves.
    #[cold]
    #[inline(never)]
    fn refill(&self, class: usize) -> *mut u8 {
        debug_assert!(self.heads[class].get().is_null());
        let size = class * SIZE_STEP;
        let mut active = self.active[class].get();
        if active.is_null() {
            active = slab::allocate();
            self.active[class].set(active);
            self.offsets[class].set(slab::START);
        }
        let offset = self.offsets[class].get();
        let batch = if offset == slab::START { 8 } else { 64 };
        let count = ((slab::BYTES - offset) / size).min(batch);
        debug_assert!(count > 0);
        // SAFETY: this pool owns the cursor. The issued cells fit in the slab,
        // are aligned, disjoint, and have not previously been issued.
        unsafe {
            slab::issue(active, count);
            let first = active.cast::<u8>().add(offset);
            let mut next = std::ptr::null_mut();
            for i in (1..count).rev() {
                let cell = first.add(i * size);
                cell.cast::<*mut u8>().write(next);
                next = cell;
            }
            self.heads[class].set(next);
            let end = offset + count * size;
            self.offsets[class].set(end);
            if slab::BYTES - end < size {
                self.active[class].set(std::ptr::null_mut());
                slab::release(active);
            }
            first
        }
    }
}

impl Drop for Pool {
    /// Releases pooled cell references and unfinished slab cursors. Slabs with
    /// escaped cells survive this thread and are freed by their final owner.
    fn drop(&mut self) {
        // The native C-main shim has already finished the program and checked
        // live values. Its process is exiting, so the OS reclaims these cached
        // free cells without walking the entire pool. Reusable JIT entries and
        // ordinary worker-thread exits retain the ownership-based cleanup.
        if !self.reclaim_on_drop.get() {
            return;
        }
        for (class, head) in self.heads.iter().enumerate() {
            let mut p = head.get();
            let mut current_slab = std::ptr::null_mut();
            let mut count = 0;
            while !p.is_null() {
                // SAFETY: `p` is an issued cell owned by this free list. Read its
                // link before releasing the reference, which may unmap the slab.
                unsafe {
                    let next = p.cast::<*mut u8>().read();
                    let owner = slab::owner(p);
                    if owner != current_slab {
                        if count != 0 {
                            slab::release_many(current_slab, count);
                        }
                        current_slab = owner;
                        count = 0;
                    }
                    count += 1;
                    p = next;
                }
            }
            if count != 0 {
                // SAFETY: every counted cell was removed from this pool's free
                // list. Consecutive cells share one ownership header, so their
                // references can be released by one atomic decrement.
                unsafe { slab::release_many(current_slab, count) };
            }
            let active = self.active[class].get();
            if !active.is_null() {
                // SAFETY: this pool owns the unfinished cursor reference.
                unsafe { slab::release(active) };
            }
        }
    }
}

thread_local! {
    static POOL: Pool = const { Pool::new() };
}

/// Pushes a dead cell `p` of class `c` onto its free list, storing the previous
/// head in `p`'s first word (the now-unused reference-count slot).
///
/// # Safety
/// `p` is a dead object's memory of class `c` (capacity `c * SIZE_STEP`, at least
/// `SIZE_STEP` bytes); it must not be used as an object again until popped.
unsafe fn pool_push(c: usize, p: *mut u8) {
    POOL.with(|pool| {
        let head = pool.heads[c].get();
        // SAFETY: `p` has room for one pointer at offset 0.
        unsafe { p.cast::<*mut u8>().write(head) };
        pool.heads[c].set(p);
    });
}

/// Pops a recycled cell of class `c`, refilling an empty class from its slab.
fn pool_pop(c: usize) -> *mut u8 {
    POOL.with(|pool| pool.take(c))
}

/// The base address of the current thread's size-class free-list heads. A
/// class-`c` head is one pointer at byte `c * SIZE_STEP` from the base. The
/// generated allocation and release paths update these slots and the intrusive
/// next pointers of free cells using the runtime's list layout.
///
/// Each head is a [`Cell`] in thread-local storage. Only the owning thread may
/// use this address. A scheduled task can resume on a different thread after
/// suspension and must never carry this pointer across that boundary.
#[unsafe(no_mangle)]
pub extern "C" fn fai_pool_heads() -> *mut u8 {
    POOL.with(|pool| pool.heads.as_ptr().cast::<u8>().cast_mut())
}

/// Allocates `size` bytes (8-aligned) from the system allocator, aborting on OOM.
fn system_alloc(size: usize) -> *mut u8 {
    if size >= large_pages::THRESHOLD {
        return large_pages::allocate(size);
    }
    let layout = Layout::from_size_align(size, ALIGN).expect("valid layout");
    // SAFETY: `layout` has nonzero size (a class capacity or a large request) and
    // valid alignment.
    let p = unsafe { std::alloc::alloc(layout) };
    if p.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    allocation_stats::acquire(allocation_stats::Kind::System, size);
    p
}

/// Returns a (large, unpooled) block of `size` bytes to the system allocator.
///
/// # Safety
/// `p` was returned by `system_alloc(size)` with the same size and alignment.
unsafe fn system_dealloc(p: *mut u8, size: usize) {
    if size >= large_pages::THRESHOLD {
        // SAFETY: this size was allocated through the corresponding large-page path.
        unsafe { large_pages::release(p, size) };
        return;
    }
    let layout = Layout::from_size_align(size, ALIGN).expect("valid layout");
    // SAFETY: `p`/`layout` match the original system allocation.
    unsafe { std::alloc::dealloc(p, layout) };
    allocation_stats::release(allocation_stats::Kind::System, size);
}

/// Allocates an object of `size` bytes with `rc = 1` and `descriptor`, returning
/// its pointer. Recycles a same-size cell from the thread-local pool when one is
/// available, otherwise issues a fresh cell from a demand-filled slab (at the
/// class capacity, so every cell of a class is interchangeable). Large objects
/// use the system allocator. The contents
/// past the header are left uninitialized — every caller writes all of an object's
/// fields. Increments the live counter.
fn alloc_obj(size: usize, descriptor: *const Descriptor) -> *mut u8 {
    if !(HEADER_SIZE..=MAX_ALLOCATION_SIZE).contains(&size) {
        fai_allocation_size_panic();
    }
    let p = alloc_raw(size);
    // SAFETY: `p` points to at least `size` writable bytes — the class capacity
    // (>= size) for a pooled cell, or exactly `size` for the large path. The
    // header overwrite repurposes any recycled cell (descriptor, size, and the
    // intrusive next-pointer that occupied the rc slot are all replaced).
    unsafe {
        write_u64(p, RC_OFFSET, 1);
        write_ptr(p, DESC_OFFSET, descriptor.cast());
        write_u64(p, SIZE_OFFSET, size as u64);
    }
    p
}

#[inline]
fn alloc_raw(size: usize) -> *mut u8 {
    if !(ALIGN..=MAX_ALLOCATION_SIZE).contains(&size) {
        fai_allocation_size_panic();
    }
    let p = match size_class(size) {
        Some(class) => pool_pop(class),
        None => system_alloc(size),
    };
    note_alloc(size);
    p
}

/// Frees an object's backing memory (no child scan) and decrements the live
/// counter. A pooled-size cell is returned to its thread-local free list for
/// reuse; a larger block is returned to the system allocator.
///
/// # Safety
/// `p` was returned by [`alloc_obj`] and is dead (its reference count is zero and
/// its children, if any, have been released); it must not be used afterward.
unsafe fn free_obj(p: *mut u8) {
    // A task/channel handle owns an `Arc` (the scheduler's state) in its slot rather
    // than a Fai child; release it before the cell's memory is reclaimed. Every
    // resource-release path funnels through here, so its `Arc` is dropped once.
    // SAFETY: `p` is a live cell with a valid descriptor; the handle slot holds the
    // raw pointer `scheduler` stored at construction.
    let size = unsafe {
        let header = header_word(p);
        if header & COMPACT_DATA != 0 {
            COMPACT_FIELDS_OFFSET + (((header >> COMPACT_FIELDS_SHIFT) & 15) as usize) * 8
        } else {
            match desc_kind(obj_descriptor(p)) {
                KIND_TASK => scheduler::drop_task_handle(read_i64(p, HANDLE_PTR_OFFSET)),
                KIND_CHANNEL => scheduler::drop_channel_handle(read_i64(p, HANDLE_PTR_OFFSET)),
                KIND_NURSERY => scheduler::drop_nursery_handle(read_i64(p, HANDLE_PTR_OFFSET)),
                KIND_NET => reactor::drop_net_handle(read_i64(p, HANDLE_PTR_OFFSET)),
                KIND_FILE => io::drop_file_handle(read_i64(p, HANDLE_PTR_OFFSET)),
                KIND_TLS => tls::drop_tls_handle(read_i64(p, HANDLE_PTR_OFFSET)),
                KIND_SQLITE => sqlite::drop_handle(read_i64(p, HANDLE_PTR_OFFSET)),
                KIND_TERMINAL => terminal::drop_handle(read_i64(p, HANDLE_PTR_OFFSET)),
                KIND_PROCESS => process::drop_handle(read_i64(p, HANDLE_PTR_OFFSET)),
                KIND_REGEX => regex_engine::drop_program(read_i64(p, HANDLE_PTR_OFFSET)),
                KIND_COMPRESSION => compression::drop_state(read_i64(p, HANDLE_PTR_OFFSET)),
                _ => {}
            }
            read_u64(p, SIZE_OFFSET) as usize
        }
    };
    // SAFETY: resource finalization is complete and `size` matches this allocation.
    unsafe { free_storage(p, size) };
}

/// Returns dead storage to its allocator after all required finalization.
///
/// # Safety
/// `p` is a dead allocation of `size` bytes and is not used after this call.
#[inline]
unsafe fn free_storage(p: *mut u8, size: usize) {
    match size_class(size) {
        // SAFETY: `p` is a dead class-`c` cell; pooling repurposes its memory.
        Some(c) => unsafe { pool_push(c, p) },
        // SAFETY: a large block was system-allocated with this exact size.
        None => unsafe { system_dealloc(p, size) },
    }
    note_free(size);
}

/// Aborts the process with a runtime error message (only reached on conditions a
/// well-typed program cannot produce, e.g. applying a non-function).
fn fai_panic(msg: &str) -> ! {
    terminal::restore_on_fault();
    process::restore_on_fault();
    eprintln!("fai runtime error: {msg}");
    std::process::abort()
}

/// Aborts before an invalid allocation size reaches a pool or system allocator.
/// Also called by generated array-capacity guards. Never returns.
#[unsafe(no_mangle)]
pub extern "C" fn fai_allocation_size_panic() -> ! {
    fai_panic("allocation size exceeds supported range")
}

// ---------------------------------------------------------------------------
// Reference counting.
// ---------------------------------------------------------------------------

/// Increments a value's reference count, returning it. No-op for immediates.
/// Shared values use atomic increments. Immortal counts are unchanged.
#[unsafe(no_mangle)]
pub extern "C" fn fai_dup(v: Value) -> Value {
    if is_boxed(v) {
        // SAFETY: a boxed value is a live object pointer.
        unsafe { rc_inc(as_obj(v)) };
    }
    v
}

/// Decrements a value's reference count, releasing it (and its children) at
/// zero. No-op for immediates.
///
/// Releasing a dead object walks its descendants with an explicit
/// worklist rather than native recursion, so dropping an arbitrarily deep
/// structure (e.g. a long list) never overflows the native stack. The common
/// case — decrementing a still-shared value — touches no worklist.
#[unsafe(no_mangle)]
pub extern "C" fn fai_drop(v: Value) {
    if !is_boxed(v) {
        return;
    }
    let p = as_obj(v);
    // SAFETY: `p` is a live object pointer.
    unsafe {
        if rc_dec_is_dead(p) {
            // Dead: release its reference-counted children and reclaim its memory.
            fai_drop_dead(v);
        }
    }
}

/// Releases the children of a dead object and reclaims its memory. Generated
/// code and [`fai_drop`] share this entry, keeping the destruction frame off
/// the immediate and still-owned paths. Child pointers are gathered before
/// recycling the parent; a wide array retains its remaining prefix as a
/// worklist continuation. All descendant walks are iterative.
///
/// # Safety
/// `v` is a boxed allocation whose count has reached zero. It must not be
/// used afterward.
#[unsafe(no_mangle)]
#[inline(never)]
pub unsafe extern "C" fn fai_drop_dead(v: Value) {
    // SAFETY: each iteration owns a dead cell. Process the fields in the
    // worklist's reverse order. A child that survives needs no bookkeeping;
    // once one dies, finish it before decrementing any earlier sibling.
    unsafe {
        let mut p = as_obj(v);
        loop {
            let header = header_word(p);
            if header & COMPACT_DATA == 0 {
                if !release_leaf(p) {
                    release_branching(p, None);
                }
                return;
            }
            let count = ((header >> COMPACT_FIELDS_SHIFT) & 15) as usize;
            let scalars = (header >> COMPACT_SCALARS_SHIFT) & 255;
            if count == 2 && scalars == 0 {
                // A list of immediate heads can recycle its entire spine
                // without a worklist. With two boxed fields, visit the tail first.
                let head = read_i64(p, COMPACT_FIELDS_OFFSET);
                let tail = read_i64(p, COMPACT_FIELDS_OFFSET + 8);
                let child = if is_boxed(head) {
                    if is_boxed(tail) && rc_dec_is_dead(as_obj(tail)) {
                        return release_branching(p, Some((1, as_obj(tail))));
                    }
                    head
                } else {
                    tail
                };
                let size = COMPACT_FIELDS_OFFSET + 16;
                pool_push(size / SIZE_STEP, p);
                note_free(size);
                if !is_boxed(child) || !rc_dec_is_dead(as_obj(child)) {
                    return;
                }
                p = as_obj(child);
                continue;
            }
            let mut dead = None;
            for i in (0..count).rev() {
                if scalars & (1 << i) != 0 {
                    continue;
                }
                let child = read_i64(p, COMPACT_FIELDS_OFFSET + i * 8);
                if !is_boxed(child) {
                    continue;
                }
                if let Some(first) = dead {
                    // Only the prefix through i still owns references. The
                    // consumed suffix may already contain dangling pointers.
                    return release_branching(p, Some((i + 1, first)));
                }
                if rc_dec_is_dead(as_obj(child)) {
                    dead = Some(as_obj(child));
                }
            }
            let size = COMPACT_FIELDS_OFFSET + count * 8;
            pool_push(size / SIZE_STEP, p);
            note_free(size);
            let Some(child) = dead else { return };
            p = child;
        }
    }
}

/// Keep worklist storage off the paths where every child survives or only
/// the last child needs further destruction.
///
/// # Safety
/// `p` is either a dead non-leaf with a descriptor, or a dead compact parent
/// with `remaining` unconsumed fields and one already-decremented dead child.
#[inline(never)]
unsafe fn release_branching(p: *mut u8, pending: Option<(usize, *mut u8)>) {
    // SAFETY: the prefix is collected before recycling the parent. Process
    // the dead child first, without a second decrement.
    unsafe {
        let mut work = DropWork::new();
        if let Some((remaining, child)) = pending {
            if let Some(last) = release_compact(p, header_word(p), remaining, &mut work) {
                work.push(last);
            }
            release_queued(child, &mut work);
        } else {
            release_other(p, &mut work);
        }
        drain(&mut work);
    }
}

/// Follow the last child directly and leave earlier siblings on the worklist.
/// Keep this walk inside the drain loop for arrays of many small values.
///
/// # Safety
/// `p` is a dead allocation which still owns all of its fields.
#[inline(always)]
unsafe fn release_queued(mut p: *mut u8, work: &mut DropWork) {
    // SAFETY: the header selects the appropriate layout and live field count.
    unsafe {
        loop {
            let header = header_word(p);
            if header & COMPACT_DATA == 0 {
                if !release_leaf(p) {
                    release_other(p, work);
                }
                return;
            }
            let count = ((header >> COMPACT_FIELDS_SHIFT) & 15) as usize;
            let Some(last) = release_compact(p, header, count, work) else { return };
            p = as_obj(last);
            if !rc_dec_is_dead(p) {
                return;
            }
        }
    }
}

/// Release a descriptor-based leaf without initializing a destruction worklist.
/// String views own a base, and native handles retain their own finalizers.
///
/// # Safety
/// `p` is a dead, descriptor-based object. A true result completes its release.
/// A false result leaves all child references intact; a uniform array may have
/// its trailing immediate slots removed from the initialized prefix.
#[inline(always)]
unsafe fn release_leaf(p: *mut u8) -> bool {
    // SAFETY: the descriptor identifies the layout before any kind-specific
    // read. Empty arrays have no initialized children; raw floats never own any.
    unsafe {
        let desc = obj_descriptor(p);
        let kind = desc_kind(desc);
        match kind {
            KIND_BYTES if std::ptr::eq(desc, &receive_cache::DESCRIPTOR) => {
                receive_cache::recycle(p);
                return true;
            }
            KIND_INT | KIND_FLOAT | KIND_STRING | KIND_BYTES => {}
            KIND_ARRAY => {
                if desc_scalar_bitmap(desc) == 0 {
                    // Skip a suffix of immediates before deciding whether the
                    // dead buffer needs a worklist. Never inspect spare slots.
                    let len = read_u64(p, ARRAY_LEN_OFFSET) as usize;
                    for index in (0..len).rev() {
                        if is_boxed(read_i64(p, ARRAY_ELEMS_OFFSET + index * 8)) {
                            if index + 1 < len {
                                write_u64(p, ARRAY_LEN_OFFSET, (index + 1) as u64);
                            }
                            return false;
                        }
                    }
                }
            }
            KIND_CLOSURE | KIND_STACK_CLOSURE => {
                let count = read_u64(p, CLOSURE_ENV_COUNT_OFFSET) as usize;
                for i in 0..count {
                    if is_boxed(read_i64(p, CLOSURE_ENV_OFFSET + i * 8)) {
                        return false;
                    }
                }
                if kind == KIND_STACK_CLOSURE {
                    return true;
                }
            }
            KIND_DATA | KIND_PAP | KIND_STACK_PAP | KIND_STRING_SLICE | KIND_TEXT_PAIRS => {
                return false;
            }
            _ => {
                free_obj(p);
                return true;
            }
        }
        free_storage(p, read_u64(p, SIZE_OFFSET) as usize);
        true
    }
}

/// Queue the still-owned prefix except for its last boxed child. Recycle
/// the complete compact cell and transfer that child to the caller.
///
/// # Safety
/// `p` is a dead compact allocation with `remaining` live initial fields.
#[inline(always)]
unsafe fn release_compact(
    p: *mut u8,
    header: u64,
    remaining: usize,
    work: &mut DropWork,
) -> Option<Value> {
    // SAFETY: compact metadata describes the initialized field region. Its size
    // is at most 128 bytes, so the corresponding eight-byte pool class exists.
    unsafe {
        let fields = ((header >> COMPACT_FIELDS_SHIFT) & 15) as usize;
        debug_assert!(header & COMPACT_DATA != 0 && remaining <= fields);
        let scalars = (header >> COMPACT_SCALARS_SHIFT) & 255;
        let mut last = None;
        for index in 0..remaining {
            if scalars & (1 << index) == 0 {
                let value = read_i64(p, COMPACT_FIELDS_OFFSET + index * 8);
                if is_boxed(value)
                    && let Some(earlier) = last.replace(value)
                {
                    work.push(earlier);
                }
            }
        }
        let size = COMPACT_FIELDS_OFFSET + fields * 8;
        pool_push(size / SIZE_STEP, p);
        note_free(size);
        last
    }
}

/// Keeps the variable-size release paths outside the compact-data drain loop.
///
/// # Safety
/// `p` is a dead descriptor-based allocation for which `release_leaf` returned false.
#[inline(never)]
unsafe fn release_other(p: *mut u8, work: &mut DropWork) {
    // SAFETY: release_leaf handled leaves and native resources. Scan the
    // remaining objects before freeing any heap-resident backing storage.
    unsafe {
        if desc_kind(obj_descriptor(p)) == KIND_ARRAY {
            release_array(p, work);
            return;
        }
        let kind = scan_push(p, work);
        if !matches!(kind, KIND_STACK_CLOSURE | KIND_STACK_PAP) {
            free_storage(p, read_u64(p, SIZE_OFFSET) as usize);
        }
    }
}

/// Releases a dead array in bounded suffix batches, preserving reverse child order.
///
/// # Safety
/// `p` is a dead uniform array ending in a boxed element. A continuation owns
/// only the remaining prefix; the allocation size and descriptor are unchanged.
unsafe fn release_array(p: *mut u8, work: &mut DropWork) {
    const BATCH: usize = DROP_INLINE - 1;
    // SAFETY: every read stays in the live prefix. Once the count reaches zero,
    // only this worklist can reach the buffer, so its length can track progress.
    unsafe {
        let size = read_u64(p, SIZE_OFFSET) as usize;
        debug_assert!(!array_obj_is_float(p));
        let len = read_u64(p, ARRAY_LEN_OFFSET) as usize;
        debug_assert!(len > 0 && is_boxed(read_i64(p, ARRAY_ELEMS_OFFSET + (len - 1) * 8)));
        let start = len.saturating_sub(BATCH);
        if start > 0 {
            // Only the worklist owns this continuation, even when the array
            // was previously shared. It runs after the suffix has drained.
            write_u64(p, ARRAY_LEN_OFFSET, start as u64);
            write_u64(p, RC_OFFSET, 1);
            work.push(from_obj(p));
        }
        for index in start..len {
            let value = read_i64(p, ARRAY_ELEMS_OFFSET + index * 8);
            if is_boxed(value) {
                work.push(value);
            }
        }
        if start == 0 {
            free_storage(p, size);
        }
    }
}

/// A fixed inline buffer keeps shallow walks allocation-free; deeper structures
/// spill onto the heap. Traversal entries have no Rust destructor.
/// Only `inline[..len]` is initialized and readable. Spill entries are newer
/// than every inline entry and are always popped first.
// Keep initialized bookkeeping together, ahead of the uninitialized payload, so
// aggregate initialization does not coalesce its zero stores across the buffer.
#[repr(C)]
struct Work<T: Copy, const N: usize> {
    len: usize,
    spill: Vec<T>,
    inline: [MaybeUninit<T>; N],
}

/// The inline worklist capacity before spilling to the heap.
const DROP_INLINE: usize = 32;
type DropWork = Work<Value, DROP_INLINE>;

impl DropWork {
    fn new() -> Self {
        #[cfg(test)]
        drop_work_tests::note_initialization();
        Self::empty()
    }
}

impl<T: Copy, const N: usize> Work<T, N> {
    fn empty() -> Self {
        Self { len: 0, spill: Vec::new(), inline: [MaybeUninit::uninit(); N] }
    }

    fn depth(&self) -> usize {
        self.len + self.spill.len()
    }

    fn push(&mut self, v: T) {
        if self.len < N {
            self.inline[self.len].write(v);
            self.len += 1;
        } else {
            self.spill.push(v);
        }
    }

    fn pop(&mut self) -> Option<T> {
        if let Some(v) = self.spill.pop() {
            return Some(v);
        }
        if self.len > 0 {
            self.len -= 1;
            // SAFETY: before decrementing, this slot belonged to the initialized
            // prefix written by push. T is Copy and has no Rust destructor.
            return Some(unsafe { self.inline[self.len].assume_init() });
        }
        None
    }
}

/// Visit the references in a compact data cell in field order.
///
/// # Safety
/// `p` is a live compact cell with the supplied header. Its slots must remain
/// initialized and owned throughout every visit.
#[inline]
unsafe fn compact_children(p: *mut u8, header: u64, mut visit: impl FnMut(Value)) {
    debug_assert_ne!(header & COMPACT_DATA, 0);
    let count = ((header >> COMPACT_FIELDS_SHIFT) & 15) as usize;
    let scalars = (header >> COMPACT_SCALARS_SHIFT) & 255;
    for i in 0..count {
        if scalars & (1 << i) != 0 {
            continue;
        }
        // SAFETY: the field count bounds the read and this is a uniform slot.
        let field = unsafe { read_i64(p, COMPACT_FIELDS_OFFSET + i * 8) };
        if is_boxed(field) {
            visit(field);
        }
    }
}

/// Pushes the boxed, reference-counted children of the live object `p` onto
/// `work` (immediates carry no count and are skipped). The child layout is
/// recovered from the object's kind, identified by its descriptor's kind tag.
///
/// # Safety
/// `p` is a live object pointer.
unsafe fn scan_push(p: *mut u8, work: &mut DropWork) -> u64 {
    // SAFETY: `p` is a live object; its descriptor and fields are in bounds.
    unsafe {
        let header = header_word(p);
        if header & COMPACT_DATA != 0 {
            compact_children(p, header, |field| work.push(field));
            return KIND_DATA;
        }
        let kind = desc_kind(obj_descriptor(p));
        if kind == KIND_DATA {
            let nfields = data_len(p);
            let offset = data_offset(p);
            // Scalar (`f64`) slots carry no reference count, so they are skipped.
            let scalar = data_scalars(p);
            for i in 0..nfields {
                if i < 64 && scalar & (1u64 << i) != 0 {
                    continue;
                }
                let field = read_i64(p, offset + i * 8);
                if is_boxed(field) {
                    work.push(field);
                }
            }
        } else if kind == KIND_CLOSURE || kind == KIND_STACK_CLOSURE {
            let env_count = read_u64(p, CLOSURE_ENV_COUNT_OFFSET) as usize;
            for i in 0..env_count {
                let slot = read_i64(p, CLOSURE_ENV_OFFSET + i * 8);
                if is_boxed(slot) {
                    work.push(slot);
                }
            }
        } else if kind == KIND_PAP || kind == KIND_STACK_PAP {
            let func = read_i64(p, PAP_FUNC_OFFSET);
            if is_boxed(func) {
                work.push(func);
            }
            let nargs = read_u64(p, PAP_NARGS_OFFSET) as usize;
            for i in 0..nargs {
                let arg = read_i64(p, PAP_ARGS_OFFSET + i * 8);
                if is_boxed(arg) {
                    work.push(arg);
                }
            }
        } else if kind == KIND_ARRAY {
            // A raw-`f64` array (`FAI_FLOAT_ARRAY_DESC`, a non-zero scalar bitmap)
            // is a leaf: its slots are unboxed floats with no reference count.
            if !array_obj_is_float(p) {
                // A boxed-element array's children are its live element slots
                // (`0..length`); the spare capacity beyond `length` is
                // uninitialized and not scanned.
                let len = read_u64(p, ARRAY_LEN_OFFSET) as usize;
                for i in 0..len {
                    let elem = read_i64(p, ARRAY_ELEMS_OFFSET + i * 8);
                    if is_boxed(elem) {
                        work.push(elem);
                    }
                }
            }
        } else if kind == KIND_TEXT_PAIRS {
            for offset in [text_pairs::SOURCE_OFFSET, text_pairs::RANGES_OFFSET] {
                let child = read_i64(p, offset);
                if is_boxed(child) {
                    work.push(child);
                }
            }
        } else if kind == KIND_STRING_SLICE {
            // A slice's one child is the inline base `String` it views.
            let base = read_i64(p, SLICE_BASE_OFFSET);
            if is_boxed(base) {
                work.push(base);
            }
        }
        // Leaf kinds (inline `String`, `Bytes`, boxed `Int`/`Float`) have no
        // children.
        kind
    }
}

/// Drains a drop worklist: decrement each queued value, freeing (and enqueuing
/// the children of) any that reaches zero. Purely iterative.
#[inline(never)]
fn drain(work: &mut DropWork) {
    while let Some(w) = work.pop() {
        // Only boxed values are ever pushed.
        let q = as_obj(w);
        // SAFETY: `q` is a live object pointer.
        unsafe {
            if rc_dec_is_dead(q) {
                release_queued(q, work);
            }
        }
    }
}

/// Reclaims a dead cell's memory directly — the deallocator the inlined drop
/// (generated code's specialized release of a known monomorphic data cell) calls
/// once it has decremented the cell to zero and released its reference-counted
/// children. Reclaims the backing memory and decrements the live-object counter.
///
/// # Safety
/// `v` must be a boxed object whose reference count has reached zero and whose
/// reference-counted children have already been released (as the inlined drop
/// guarantees); it must not be used afterward.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_free(v: Value) {
    // SAFETY: the caller guarantees `v` is a boxed, dead, child-released object,
    // so its size header is valid and its memory matches the original allocation.
    unsafe { free_obj(as_obj(v)) };
}

/// Marks `v` and its reachable boxed subgraph as **shared across tasks**, so every
/// subsequent reference-count operation on them is atomic. Called when a value
/// can be observed by multiple tasks, including spawned thunks and task
/// results. Returns `v` for chaining; the count is unchanged (only the
/// representation flips). No-op for an immediate.
///
/// Idempotent: an already-shared or immortal object is left untouched, and its
/// subgraph (already shared, or never reference-counted) is not revisited. The walk
/// is iterative (a worklist) so a deep structure never overflows the native stack,
/// and the acyclic heap guarantees it terminates. Marking runs on the owning task
/// *before* the value is handed off, so the non-atomic writes here cannot race a
/// consumer; the hand-off (channel/scheduler synchronization) is the happens-before
/// edge that publishes the marks.
#[unsafe(no_mangle)]
pub extern "C" fn fai_mark_shared(v: Value) -> Value {
    if is_boxed(v) {
        let mut work = DropWork::new();
        // SAFETY: a boxed value is a live object pointer.
        unsafe { mark_shared_one(as_obj(v), &mut work) };
        while let Some(w) = work.pop() {
            // SAFETY: only boxed children are pushed onto the worklist.
            unsafe { mark_shared_one(as_obj(w), &mut work) };
        }
    }
    v
}

/// A channel hands each message to one receiver or discard path under its
/// lock. A compact root with one local owner can transfer that ownership,
/// as can an independently unique leaf in one of its fields. Inspect at
/// most fifteen slots again on a subsequent send. Nested graphs, retained
/// aliases and views still need transitive publication.
fn publish_message(v: Value) {
    if !is_boxed(v) {
        return;
    }
    let p = as_obj(v);
    // SAFETY: the send owns the boxed root and its fields until publication
    // finishes. The channel lock orders access to each transferred owner.
    unsafe {
        let header = header_word(p);
        if header & RC_STATE_MASK == 1 && header & COMPACT_DATA != 0 {
            compact_children(p, header, |field| {
                publish_message_part(field, header_word(as_obj(field)))
            });
        } else {
            publish_message_part(v, header);
        }
    }
}

/// # Safety
/// `v` is a boxed message or a direct boxed field of an exclusively moved
/// message. `header` was read atomically from that value.
#[inline]
unsafe fn publish_message_part(v: Value, header: u64) {
    let rc = header & RC_STATE_MASK;
    if rc >= IMMORTAL_RC {
        return;
    }
    if header & COMPACT_DATA == 0 {
        // SAFETY: this is a live descriptor-based object. Only inline
        // storage qualifies: a String slice can share its base with a sender.
        let kind = unsafe { desc_kind(obj_descriptor(as_obj(v))) };
        if matches!(kind, KIND_BYTES | KIND_STRING | KIND_INT | KIND_FLOAT) {
            if rc != 1 {
                // SAFETY: aliases exist, but all are local before this
                // handoff. An inline leaf has no descendants to visit.
                unsafe { mark_local_shared(as_obj(v), header) };
            }
            return;
        }
    }
    fai_mark_shared(v);
}

/// # Safety
/// The live object is local to this task. Its current header is `header`.
#[inline]
unsafe fn mark_local_shared(p: *mut u8, header: u64) {
    debug_assert!(header & RC_STATE_MASK < IMMORTAL_RC);
    // SAFETY: the channel or task handoff publishes this local store.
    unsafe { write_u64(p, RC_OFFSET, header | MT_FLAG) };
}

/// Publish one local object and enqueue its boxed children. Never demote a
/// shared count, even if the current snapshot shows a single remaining owner.
///
/// # Safety
/// `p` is live.
#[inline]
unsafe fn mark_shared_one(p: *mut u8, work: &mut DropWork) {
    // SAFETY: `p` is live; its count word and children are in bounds.
    unsafe {
        let header = header_word(p);
        let rc = header & RC_STATE_MASK;
        if rc < IMMORTAL_RC {
            mark_local_shared(p, header);
            scan_push(p, work);
        }
        // Already shared (`MT_FLAG` set ⇒ `rc ≥ MT_FLAG > IMMORTAL_RC`) or immortal
        // (`rc ≥ IMMORTAL_RC`): nothing to do, and the subgraph is already covered.
    }
}

// ---------------------------------------------------------------------------
// Data values (constructors, records, tuples).
// ---------------------------------------------------------------------------

/// Construct an all-uniform compact cell using the compiler's precomputed
/// header. Constant arity fixes both the allocation class and the slot stores.
///
/// # Safety
/// `header` describes exactly `N` uniform fields with one local owner. Every
/// field transfers one owned reference or is an immediate. `token` must be
/// null or an owned reset cell.
#[inline(always)]
unsafe fn make_compact<const N: usize>(token: Value, header: u64, fields: [Value; N]) -> Value {
    let tag = ((header >> COMPACT_TAG_SHIFT) & 2047) as u32;
    debug_assert_eq!(compact_data_metadata(tag, N, 0).map(|m| m | 1), Some(header));
    let size = COMPACT_FIELDS_OFFSET + N * 8;
    // SAFETY: a non-null token owns a reset cell, including its size metadata.
    let p = unsafe { take_reuse_storage(token, size) }.unwrap_or_else(|| alloc_raw(size));
    // SAFETY: the allocation holds the compact header and all N owned words.
    unsafe {
        write_u64(p, RC_OFFSET, header);
        for (i, field) in fields.into_iter().enumerate() {
            write_i64(p, COMPACT_FIELDS_OFFSET + i * 8, field);
        }
    }
    from_obj(p)
}

/// Native hosts know the exact tag and field count of their small results.
/// Each uniform word transfers one owned value, just as in generated code.
#[inline]
fn compact_value<const TAG: u32, const N: usize>(fields: [Value; N]) -> Value {
    let header = const { compact_data_metadata(TAG, N, 0).expect("compact host value") | 1 };
    // SAFETY: the constant header describes exactly the N supplied uniform
    // words with one local owner. No storage is being reused.
    unsafe { make_compact(NO_REUSE, header, fields) }
}

fn ok_result(value: Value) -> Value {
    compact_value::<0, 1>([value])
}

fn err_result(message: &str) -> Value {
    compact_value::<1, 1>([make_string(message.as_bytes())])
}

fn some_value(value: Value) -> Value {
    compact_value::<1, 1>([value])
}

/// Build a compact one-field value without a spilled field array.
///
/// # Safety
/// `header` is the initial compact header for one owned uniform field.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_make_compact1(header: u64, field: Value) -> Value {
    // SAFETY: the caller supplies the complete header and its owned payload.
    unsafe { make_compact(NO_REUSE, header, [field]) }
}

/// Build a compact two-field value without a spilled field array.
///
/// # Safety
/// `header` is the initial compact header for two owned uniform fields.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_make_compact2(header: u64, first: Value, second: Value) -> Value {
    // SAFETY: the caller supplies the complete header and both owned slots.
    unsafe { make_compact(NO_REUSE, header, [first, second]) }
}

/// Build a compact three-field value without a spilled field array.
///
/// # Safety
/// `header` is the initial compact header for three owned uniform fields.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_make_compact3(
    header: u64,
    first: Value,
    second: Value,
    third: Value,
) -> Value {
    // SAFETY: the three owned slots match the supplied header.
    unsafe { make_compact(NO_REUSE, header, [first, second, third]) }
}

/// Build a compact four-field value without a spilled field array.
///
/// # Safety
/// `header` is the initial compact header for four owned uniform fields.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_make_compact4(
    header: u64,
    first: Value,
    second: Value,
    third: Value,
    fourth: Value,
) -> Value {
    // SAFETY: the four owned slots match the supplied header.
    unsafe { make_compact(NO_REUSE, header, [first, second, third, fourth]) }
}

/// Rebuild a compact one-field value, allocating if the token cannot be used.
///
/// # Safety
/// `token` is null or an owned reset cell. `header` is the initial compact
/// header for one owned uniform field.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_reuse_compact1(token: Value, header: u64, field: Value) -> Value {
    // SAFETY: the caller supplies the token, header and matching payload.
    unsafe { make_compact(token, header, [field]) }
}

/// Rebuild a compact two-field value, allocating if the token cannot be used.
///
/// # Safety
/// `token` is null or an owned reset cell. `header` is the initial compact
/// header for two owned uniform fields.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_reuse_compact2(
    token: Value,
    header: u64,
    first: Value,
    second: Value,
) -> Value {
    // SAFETY: the caller supplies the token, header and both matching slots.
    unsafe { make_compact(token, header, [first, second]) }
}

/// Rebuild a compact three-field value, allocating if the token cannot be used.
///
/// # Safety
/// `token` is null or an owned reset cell. `header` is the initial compact
/// header for three owned uniform fields.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_reuse_compact3(
    token: Value,
    header: u64,
    first: Value,
    second: Value,
    third: Value,
) -> Value {
    // SAFETY: the caller transfers the token and all three matching slots.
    unsafe { make_compact(token, header, [first, second, third]) }
}

/// Rebuild a compact four-field value, allocating if the token cannot be used.
///
/// # Safety
/// `token` is null or an owned reset cell. `header` is the initial compact
/// header for four owned uniform fields.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_reuse_compact4(
    token: Value,
    header: u64,
    first: Value,
    second: Value,
    third: Value,
    fourth: Value,
) -> Value {
    // SAFETY: the caller transfers the token and all four matching slots.
    unsafe { make_compact(token, header, [first, second, third, fourth]) }
}

/// Allocates a data value `{ tag, fields… }` (rc = 1), copying `nfields` owned
/// values from `fields` (ownership transfers in). Nullary constructors never
/// reach here — codegen represents them as tagged immediates.
///
/// # Safety
/// `fields` must point to `nfields` owned values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_make_data(tag: i64, nfields: i64, fields: *const i64) -> Value {
    // SAFETY: the shared descriptor marks every supplied field as an owned word.
    unsafe { fai_make_data_scalar(&FAI_DATA_DESC, tag, nfields, fields) }
}

/// Allocates a data value `{ tag, fields… }` carrying the per-shape descriptor
/// `desc` (whose scalar bitmap marks which slots are raw `f64`), copying `nfields`
/// words from `fields`. A scalar slot's word is raw float bits (no reference
/// count); a uniform slot's is an owned value (ownership transfers in). The plain
/// [`fai_make_data`] handles the all-uniform case.
///
/// # Safety
/// `desc` is a valid `KIND_DATA` descriptor whose bitmap matches the field layout;
/// `fields` points to `nfields` words, each owned unless its slot is scalar.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_make_data_scalar(
    desc: *const Descriptor,
    tag: i64,
    nfields: i64,
    fields: *const i64,
) -> Value {
    let n = usize::try_from(nfields).unwrap_or_else(|_| fai_allocation_size_panic());
    // SAFETY: the caller supplies a valid data descriptor.
    let layout = DataLayout::new(tag, n, unsafe { desc_scalar_bitmap(desc) });
    let p = alloc_raw(layout.size);
    // SAFETY: `p` has room for the tag and `n` fields; `fields` points to `n`.
    unsafe {
        layout.initialize(p, desc, tag);
        for i in 0..n {
            write_i64(p, layout.fields_offset + i * 8, *fields.add(i));
        }
    }
    from_obj(p)
}

/// Converts a niche Scheme-A `Option` (`None` is the immediate `1`, `Some p` is
/// the payload pointer `p`) to the standard boxed representation, consuming `v`. A
/// `None` is already `1` in both forms; a `Some` wraps the payload in a fresh
/// `{ Some, p }` cell (the payload's ownership transfers in). Used at a boundary
/// where a niche value flows into a uniform slot.
#[unsafe(no_mangle)]
pub extern "C" fn fai_niche_a_to_std(v: Value) -> Value {
    if !is_boxed(v) {
        return v;
    }
    some_value(v)
}

/// Converts a standard boxed `Option` to the niche Scheme-A representation,
/// consuming `o`. A standard `None` (immediate `1`) is already the niche `None`; a
/// standard `Some` cell yields its payload — freeing the wrapper shell directly
/// when unique (handing its payload ref to the caller), else duplicating the
/// payload and decrementing the still-shared wrapper.
#[unsafe(no_mangle)]
pub extern "C" fn fai_std_to_niche_a(o: Value) -> Value {
    if !is_boxed(o) {
        return o;
    }
    let p = as_obj(o);
    // SAFETY: a boxed standard `Option` is a `Some` cell with one field (the
    // payload); reading the count and field is in bounds.
    unsafe {
        let payload = read_i64(p, data_offset(p));
        // Drop the wrapper shell: if it was the last reference, free it and the
        // payload reference it held transfers to the caller; otherwise the shell
        // lives on, so the caller takes its own reference. Both steps are
        // shared-aware (atomic when the value crossed a task boundary).
        if rc_dec_is_dead(p) {
            free_obj(p);
        } else {
            fai_dup(payload);
        }
        payload
    }
}

/// Whether `v` is the niche `None` sentinel (a boxed `KIND_NONE` object).
fn is_none_sentinel(v: Value) -> bool {
    // SAFETY: a boxed value has a valid descriptor pointer.
    is_boxed(v) && unsafe { object_kind(as_obj(v)) == KIND_NONE }
}

/// Converts a niche Scheme-B `Option` (`None` is the sentinel, `Some x` is `x` in
/// its uniform representation) to the standard boxed representation, consuming `v`.
/// `None` becomes the immediate `1`; a `Some` wraps the payload in a `{ Some, x }`
/// cell. Used where a niche value flows into a uniform slot.
#[unsafe(no_mangle)]
pub extern "C" fn fai_niche_b_to_std(v: Value) -> Value {
    if is_none_sentinel(v) {
        // Standard `None` is the nullary tag-0 immediate `(0 << 1) | 1`. The sentinel
        // is immortal and never reference-counted, so consuming this `None` releases
        // nothing.
        return 1;
    }
    some_value(v)
}

/// Converts a standard boxed `Option` to the niche Scheme-B representation,
/// consuming `o`. A standard `None` (immediate `1`) becomes the sentinel; a
/// standard `Some` cell yields its payload (freeing/duplicating the wrapper as in
/// [`fai_std_to_niche_a`]).
#[unsafe(no_mangle)]
pub extern "C" fn fai_std_to_niche_b(o: Value) -> Value {
    if !is_boxed(o) {
        // Standard `None` (immediate, no count) → the niche `None` sentinel, which is
        // immortal and never reference-counted (so no `dup`).
        return fai_none_value();
    }
    let p = as_obj(o);
    // SAFETY: a boxed standard `Option` is a `Some` cell with one field.
    unsafe {
        let payload = read_i64(p, data_offset(p));
        // As `fai_std_to_niche_a`: drop the wrapper (shared-aware), transferring or
        // duplicating the payload reference depending on whether the shell was last.
        if rc_dec_is_dead(p) {
            free_obj(p);
        } else {
            fai_dup(payload);
        }
        payload
    }
}

/// Reads a data value's constructor tag (**borrowing** `v`), as an immediate
/// `Int`. A nullary constructor is an immediate whose payload is its tag. The
/// base is not released here; its owner drops it once at its last use.
#[unsafe(no_mangle)]
pub extern "C" fn fai_data_tag(v: Value) -> Value {
    let tag = if is_boxed(v) {
        // SAFETY: a boxed data value has a tag in its compact or extended header.
        unsafe { object_data_tag(as_obj(v)) as i64 }
    } else {
        v >> 1
    };
    imm_int(tag)
}

/// Projects field `index` of a data value, returning an owned reference to it and
/// **borrowing** `v` (the base is not released here — its owner drops it once at
/// its last use; the projected field is duplicated so it outlives that drop).
///
/// A scalar `f64` slot holds raw bits, not a uniform value, so this generic
/// projection (reached only when the caller's static type does not know the field
/// is `Float`) boxes the bits into a fresh `Float` — the uniform value the caller
/// expects. A concrete `Float` projection reads the bits directly in generated
/// code and never calls here.
#[unsafe(no_mangle)]
pub extern "C" fn fai_data_field(v: Value, index: i64) -> Value {
    let i = index as usize;
    // SAFETY: `v` is a boxed data value with at least `index + 1` fields.
    unsafe {
        let bits = read_i64(as_obj(v), data_offset(as_obj(v)) + i * 8);
        if slot_is_scalar(as_obj(v), i) {
            // A fresh box (rc = 1) owned by the caller; the cell keeps its bits.
            fai_box_float(bits)
        } else {
            fai_dup(bits);
            bits
        }
    }
}

/// Borrows a compiler-proven uniform field without acquiring a reference.
/// The caller keeps the field's ultimate owner live through every borrowed use.
#[unsafe(no_mangle)]
pub extern "C" fn fai_data_peek(v: Value, index: Value) -> Value {
    let index = unbox_int(index) as usize;
    // SAFETY: the compiler proves a valid uniform slot and preserves the base's
    // owner. No raw scalar bits are exposed as a reference-counted value.
    unsafe { read_i64(as_obj(v), data_offset(as_obj(v)) + index * 8) }
}

/// Row-polymorphic record update with the field at `index` (an immediate `Int`
/// slot) replaced by `value`. When `record` is the unique owner, the field is
/// overwritten **in place** (no allocation, no copying); otherwise a fresh copy is
/// built. Consumes `record` and `value`; the replaced field is released.
///
/// Descriptor-aware: `value` arrives uniform (boxed). If it is a `Float`, the
/// updated slot is made scalar (an unboxed `f64`), so its bits are stored and its
/// box consumed; other fields keep their original physical layout. A
/// non-`Float` value is stored as the uniform word. The replaced field is released
/// only when its slot was uniform (a scalar slot carries no reference count). When
/// the update changes the slot's float-ness (a type-changing `{ r with x = v }`),
/// the result carries a descriptor for the new bitmap (the shared
/// [`FAI_DATA_DESC`] when none remain scalar, else an interned per-shape one).
#[unsafe(no_mangle)]
pub extern "C" fn fai_record_update(record: Value, index: Value, value: Value) -> Value {
    let slot = unbox_int(index) as usize;
    // SAFETY: `record` is a boxed data value; `slot` is a valid field index.
    unsafe {
        let p = as_obj(record);
        let old_bitmap = data_scalars(p);
        let old_offset = data_offset(p);
        let old_slot_scalar = slot < 64 && old_bitmap & (1u64 << slot) != 0;
        // The new field is scalar iff the replacement is a `Float` (and the slot is
        // representable in the bitmap).
        let new_slot_scalar =
            slot < 64 && is_boxed(value) && object_kind(as_obj(value)) == KIND_FLOAT;
        let new_bitmap = if new_slot_scalar {
            old_bitmap | (1u64 << slot)
        } else if slot < 64 {
            old_bitmap & !(1u64 << slot)
        } else {
            old_bitmap
        };
        // The word to store: a scalar slot takes the float's raw bits (consuming the
        // box); a uniform slot takes the value word itself. Computed once.
        let stored = if new_slot_scalar {
            let bits = read_i64(as_obj(value), FLOAT_VALUE_OFFSET);
            fai_drop(value);
            bits
        } else {
            value
        };

        let tag = object_data_tag(p) as i64;
        let n = data_len(p);
        let layout = DataLayout::new(tag, n, new_bitmap);
        let descriptor = if layout.metadata.is_some() {
            &raw const FAI_DATA_DESC
        } else {
            intern_data_descriptor(new_bitmap)
        };
        // A representation-changing update may need a different header size.
        if rc_load(p) == 1 && layout.size == object_size(p) && layout.fields_offset == old_offset {
            let old = read_i64(p, old_offset + slot * 8);
            write_i64(p, old_offset + slot * 8, stored);
            // A scalar (raw) old field carries no reference count.
            if !old_slot_scalar {
                fai_drop(old);
            }
            layout.initialize(p, descriptor, tag);
            return record;
        }
        // Shared: copy the record with the field replaced, under the new bitmap.
        let q = alloc_raw(layout.size);
        layout.initialize(q, descriptor, tag);
        for i in 0..n {
            if i == slot {
                write_i64(q, layout.fields_offset + i * 8, stored);
            } else {
                let field = read_i64(p, old_offset + i * 8);
                // A scalar (raw) field is copied as bits; a uniform one is dup'd.
                if !(i < 64 && old_bitmap & (1u64 << i) != 0) {
                    fai_dup(field);
                }
                write_i64(q, layout.fields_offset + i * 8, field);
            }
        }
        // Release this reference; dropping it releases the copied-out uniform fields
        // once (balancing the dups), skips scalar slots, and releases the replaced
        // field once when it was uniform.
        fai_drop(record);
        from_obj(q)
    }
}

// ---------------------------------------------------------------------------
// Arrays: a contiguous, growable sequence.
// ---------------------------------------------------------------------------
//
// Layout: the object header, then `length` (the live element count) at
// `ARRAY_LEN_OFFSET`, then the element slots at `ARRAY_ELEMS_OFFSET`. Capacity —
// the number of slots the allocation holds — is *derived* from the object's size
// (`(size - ARRAY_ELEMS_OFFSET) / 8`), not stored, so a unique array grows in
// place into its spare capacity. Only slots `0..length` are live (initialized,
// reference-counted, compared); the slots beyond are uninitialized spare.
//
// Mutation follows the same uniqueness rule as `fai_record_update`: the unique
// owner mutates in place, a shared array is copied. An out-of-bounds index aborts
// (a value error, like division by zero); the standard library's safe `get`/`set`
// bounds-check first and never reach that path.

/// An array's live element count.
///
/// # Safety
/// `v` is a boxed `Array`.
unsafe fn array_len(v: Value) -> usize {
    // SAFETY: a boxed array stores its length at `ARRAY_LEN_OFFSET`.
    unsafe { read_u64(as_obj(v), ARRAY_LEN_OFFSET) as usize }
}

/// An array's capacity (element slots the allocation holds), derived from its size.
///
/// # Safety
/// `v` is a boxed `Array`.
unsafe fn array_cap(v: Value) -> usize {
    // SAFETY: a boxed array stores its allocation size in the header.
    let size = unsafe { read_u64(as_obj(v), SIZE_OFFSET) } as usize;
    (size - ARRAY_ELEMS_OFFSET) / 8
}

/// Allocates an array object of `length` live slots within `cap` total capacity
/// (slots past `length` are left uninitialized for in-place growth). `cap` must be
/// at least `length`.
fn alloc_array(length: usize, cap: usize) -> *mut u8 {
    debug_assert!(cap >= length);
    let size = checked_buffer_size(ARRAY_ELEMS_OFFSET, cap, 8)
        .unwrap_or_else(|| fai_allocation_size_panic());
    let p = alloc_obj(size, &FAI_ARRAY_DESC);
    // SAFETY: `p` has room for the length field and `cap` slots.
    unsafe { write_u64(p, ARRAY_LEN_OFFSET, length as u64) };
    p
}

/// Marks the array buffer at `p` as holding raw, unboxed `f64` elements
/// ([`FAI_FLOAT_ARRAY_DESC`]) — the self-tag a float `push` applies, and what the
/// copy/grow paths re-apply to a freshly allocated buffer that inherits a float
/// source's elements (a new buffer is born with the plain `FAI_ARRAY_DESC`).
///
/// # Safety
/// `p` must point to a valid live `Array` object.
#[inline]
unsafe fn stamp_float_array(p: *mut u8) {
    // SAFETY: `p` is a live array object; overwriting its descriptor pointer with
    // another `KIND_ARRAY` descriptor preserves its kind and layout.
    unsafe { write_ptr(p, DESC_OFFSET, std::ptr::addr_of!(FAI_FLOAT_ARRAY_DESC).cast()) };
}

/// The capacity to grow to so an array of capacity `cap` can hold `needed`
/// elements: double from a small base until it fits, saturating at the buffer's
/// allocation limit. An impossible request fails before growth arithmetic.
fn grow_cap(cap: usize, needed: usize, max: usize) -> usize {
    if cap > max || needed > max {
        fai_allocation_size_panic();
    }
    let mut c = if cap == 0 { 4.min(max) } else { cap };
    while c < needed {
        c = c.saturating_mul(2).min(max);
    }
    c
}

/// Builds an empty array with room for `cap` elements (`Array.withCapacity`).
/// Capacity is a hint: pushes within it append in place, beyond it grow. Consumes
/// `cap`, including a boxed integer. Negative capacities are clamped to zero.
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_with_capacity(cap: Value) -> Value {
    let count = unbox_int(cap).max(0);
    fai_drop(cap);
    let count = usize::try_from(count).unwrap_or_else(|_| fai_allocation_size_panic());
    from_obj(alloc_array(0, count))
}

/// Builds a checked repeated array, consuming the count and the repeated value.
/// The value is evaluated once; boxed elements retain immutable shared ownership.
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_repeat(count: Value, value: Value) -> Value {
    let length = unbox_int(count).max(0);
    fai_drop(count);
    let length = usize::try_from(length).unwrap_or_else(|_| fai_allocation_size_panic());
    let array = alloc_array(0, length);
    // SAFETY: checked allocation reserves every slot. The private buffer is not
    // exposed until all slots and its final length are initialized.
    unsafe {
        large_pages::prepare_fill(array, ARRAY_ELEMS_OFFSET + length * 8);
        if length == 0 {
            fai_drop(value);
        } else if !is_boxed(value) {
            std::slice::from_raw_parts_mut(array.add(ARRAY_ELEMS_OFFSET).cast::<Value>(), length)
                .fill(value);
        } else if object_kind(as_obj(value)) == KIND_FLOAT {
            let bits = read_i64(as_obj(value), FLOAT_VALUE_OFFSET);
            std::slice::from_raw_parts_mut(array.add(ARRAY_ELEMS_OFFSET).cast::<Value>(), length)
                .fill(bits);
            stamp_float_array(array);
            fai_drop(value);
        } else {
            write_i64(array, ARRAY_ELEMS_OFFSET, value);
            for index in 1..length {
                write_i64(array, ARRAY_ELEMS_OFFSET + index * 8, fai_dup(value));
            }
        }
        write_u64(array, ARRAY_LEN_OFFSET, length as u64);
    }
    from_obj(array)
}

/// Allocates an `Array` buffer of exactly `size` bytes (header + length slot +
/// element slots), writing the object header (rc = 1, descriptor, size) and
/// counting the allocation, with the length field left for the caller to set. The
/// out-of-line fallback the inlined array-construction / push-grow fast path calls
/// when the size is unpooled (larger than [`MAX_POOLED_SIZE`]) or the thread-local
/// free list for its size class was empty; the inline fast path otherwise pops a
/// recycled cell and writes the header itself. `size` is a raw byte count (not a
/// tagged `Int`), at least [`ARRAY_ELEMS_OFFSET`] and a multiple of [`SIZE_STEP`],
/// as code generation derives it from the (clamped, non-negative) capacity.
#[unsafe(no_mangle)]
pub extern "C" fn fai_alloc_array(size: Value) -> Value {
    let size = usize::try_from(size).unwrap_or_else(|_| fai_allocation_size_panic());
    if !(ARRAY_ELEMS_OFFSET..=MAX_ALLOCATION_SIZE).contains(&size)
        || !size.is_multiple_of(SIZE_STEP)
    {
        fai_allocation_size_panic();
    }
    from_obj(alloc_obj(size, &FAI_ARRAY_DESC))
}

/// Same checked raw byte count and uninitialized length as [`fai_alloc_array`].
/// The caller will fill the entire array without intervening callbacks.
#[unsafe(no_mangle)]
pub extern "C" fn fai_alloc_array_for_fill(size: Value) -> Value {
    let array = fai_alloc_array(size);
    // SAFETY: the fresh array has its header and no exposed slots.
    unsafe { large_pages::prepare_fill(as_obj(array), size as usize) };
    array
}

/// An array's length as an immediate `Int` (operand consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_length(arr: Value) -> Value {
    // SAFETY: `arr` is a boxed array (guaranteed by typing).
    let len = unsafe { array_len(arr) };
    fai_drop(arr);
    imm_int(len as i64)
}

/// An array's length, *borrowing* the operand (the caller releases it).
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_length_borrowed(arr: Value) -> Value {
    // SAFETY: `arr` is a boxed array.
    imm_int(unsafe { array_len(arr) } as i64)
}

/// Aborts on an out-of-bounds array index — a value error the well-typed safe API
/// guards against (the unchecked fast path and standard-library internals reach
/// this only on a genuine bug, never from user code).
fn array_bounds_check(index: usize, len: usize) {
    if index >= len {
        fai_panic("array index out of bounds");
    }
}

/// Aborts with the located out-of-bounds message. Called from inlined `Array`
/// element access (`Prim.arrayGet`) when its own bounds check fails, so an
/// out-of-bounds unchecked access aborts exactly as the runtime path does rather
/// than reading past the buffer. Never returns.
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_index_panic() {
    fai_panic("array index out of bounds");
}

/// Aborts with a distinct message when a bounds check the compiler *elided* (as
/// provably redundant) would in fact have failed. Reached only from the
/// bounds-check-elimination shadow check, which generative tests enable to turn an
/// unsound elision into a loud, located failure rather than a silent out-of-bounds
/// access. Never emitted by normal builds. Never returns.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bce_unsound_panic() {
    fai_panic("bounds-check elimination unsound: index out of bounds");
}

/// Element `index`, returning an owned reference and consuming `arr`. A boxed
/// element is duplicated so it outlives `arr`'s drop; a raw-`f64` element (a float
/// array) is boxed into a fresh owned `Float`. Out-of-bounds aborts.
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_get(arr: Value, index: Value) -> Value {
    let index = unbox_int(index) as usize;
    // SAFETY: `arr` is a boxed array; the slot is in bounds after the check.
    unsafe {
        array_bounds_check(index, array_len(arr));
        let p = as_obj(arr);
        let slot = read_i64(p, ARRAY_ELEMS_OFFSET + index * 8);
        if array_obj_is_float(p) {
            // Raw `f64` slot: box a fresh owned `Float`; the array (a leaf) frees
            // its buffer on drop without touching the unboxed slots.
            let boxed = fai_box_float(slot);
            fai_drop(arr);
            boxed
        } else {
            fai_dup(slot);
            fai_drop(arr);
            slot
        }
    }
}

/// Element `index`, *borrowing* `arr` (the caller releases it). A boxed element is
/// duplicated so the returned reference is owned independently; a raw-`f64` element
/// is boxed into a fresh owned `Float`. Out-of-bounds aborts.
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_get_borrowed(arr: Value, index: Value) -> Value {
    let index = unbox_int(index) as usize;
    // SAFETY: `arr` is a boxed array; the slot is in bounds after the check.
    unsafe {
        array_bounds_check(index, array_len(arr));
        let p = as_obj(arr);
        let slot = read_i64(p, ARRAY_ELEMS_OFFSET + index * 8);
        if array_obj_is_float(p) { fai_box_float(slot) } else { fai_dup(slot) }
    }
}

/// Borrows a data-valued array slot without changing its reference count. Both
/// operands are borrowed. The compiler proves that every use inspects the slot
/// while the array remains live; scalar/generic Float slots do not use this ABI.
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_peek(arr: Value, index: Value) -> Value {
    let index = unbox_int(index) as usize;
    // SAFETY: typing establishes an array of non-Float data values, and the
    // bounds check validates the slot. Its owner retains the returned reference.
    unsafe {
        array_bounds_check(index, array_len(arr));
        debug_assert!(!array_obj_is_float(as_obj(arr)));
        read_i64(as_obj(arr), ARRAY_ELEMS_OFFSET + index * 8)
    }
}

/// Consumes an array and returns a uniquely owned buffer with the same contents.
/// The compiler uses this before moving slots through a same-type map callback.
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_unique(arr: Value) -> Value {
    let p = as_obj(arr);
    // SAFETY: typing guarantees an owned array. Its live slots belong to the
    // result directly when unique, or are duplicated into a fresh buffer.
    unsafe {
        if rc_load(p) == 1 {
            return arr;
        }
        let len = array_len(arr);
        let q = alloc_array(len, len);
        let is_float = array_obj_is_float(p);
        if is_float {
            stamp_float_array(q);
        }
        note_array_copy();
        for i in 0..len {
            let value = read_i64(p, ARRAY_ELEMS_OFFSET + i * 8);
            write_i64(q, ARRAY_ELEMS_OFFSET + i * 8, if is_float { value } else { fai_dup(value) });
        }
        fai_drop(arr);
        from_obj(q)
    }
}

/// Reverse the initialized slots, consuming the input. A retained array
/// of length zero or one already has the requested order.
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_reverse(arr: Value) -> Value {
    // SAFETY: the primitive consumes a live array with an initialized prefix.
    let len = unsafe { array_len(arr) };
    if len < 2 {
        return arr;
    }
    let owned = fai_array_unique(arr);
    // SAFETY: the ownership gate returns a private array with the same length.
    // Its aligned prefix consists of exactly `len` initialized words. Moving
    // the words neither acquires nor releases a child and preserves raw Float
    // bits. Spare capacity lies outside this slice.
    unsafe {
        let start = as_obj(owned).add(ARRAY_ELEMS_OFFSET).cast::<Value>();
        std::slice::from_raw_parts_mut(start, len).reverse();
    }
    owned
}

/// Moves one element out of a uniquely owned array, borrowing the buffer. The
/// compiler restores that slot before the buffer can be observed or shared.
/// The empty slot is drop-safe, including if execution stops inside the callback.
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_take(arr: Value, index: Value) -> Value {
    let slot = unbox_int(index) as usize;
    fai_drop(index);
    let p = as_obj(arr);
    // SAFETY: owned map lowering first calls array_unique, then takes and fills
    // each in-bounds slot exactly once without publishing the buffer.
    unsafe {
        debug_assert_eq!(rc_load(p), 1);
        array_bounds_check(slot, array_len(arr));
        let value = read_i64(p, ARRAY_ELEMS_OFFSET + slot * 8);
        write_i64(p, ARRAY_ELEMS_OFFSET + slot * 8, FAI_UNIT);
        if array_obj_is_float(p) { fai_box_float(value) } else { value }
    }
}

/// Restores a previously taken array slot, consuming the buffer and element.
/// The compiler guarantees unique ownership and that the old slot is empty.
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_put(arr: Value, index: Value, value: Value) -> Value {
    let slot = unbox_int(index) as usize;
    fai_drop(index);
    let p = as_obj(arr);
    // SAFETY: this is the restoring half of the compiler's take/put protocol;
    // the map preserves the element type, including the raw-float self-tag.
    unsafe {
        debug_assert_eq!(rc_load(p), 1);
        array_bounds_check(slot, array_len(arr));
        let stored = if array_obj_is_float(p) {
            let bits = read_i64(as_obj(value), FLOAT_VALUE_OFFSET);
            fai_drop(value);
            bits
        } else {
            value
        };
        write_i64(p, ARRAY_ELEMS_OFFSET + slot * 8, stored);
    }
    arr
}

/// Replaces element `index` with `value`, consuming `arr` and `value`. The unique
/// owner overwrites in place (releasing the old element); a shared array is copied
/// with the element replaced. Out-of-bounds aborts.
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_set(arr: Value, index: Value, value: Value) -> Value {
    let index = unbox_int(index) as usize;
    // SAFETY: `arr` is a boxed array; the slot is in bounds after the check.
    unsafe {
        let len = array_len(arr);
        array_bounds_check(index, len);
        let p = as_obj(arr);
        // A non-empty array is already self-tagged, so its descriptor flag tells us
        // whether the slots are raw `f64`. For a float array the incoming `value`
        // is a boxed `Float`; store its raw bits and release the transient box.
        let is_float = array_obj_is_float(p);
        let stored = if is_float {
            let bits = read_i64(as_obj(value), FLOAT_VALUE_OFFSET);
            fai_drop(value);
            bits
        } else {
            value
        };
        // Unique owner: overwrite the slot in place. A boxed old element is
        // released; a raw `f64` old slot carries no count, so there is nothing to
        // release.
        if rc_load(p) == 1 {
            if is_float {
                write_i64(p, ARRAY_ELEMS_OFFSET + index * 8, stored);
            } else {
                let old = read_i64(p, ARRAY_ELEMS_OFFSET + index * 8);
                write_i64(p, ARRAY_ELEMS_OFFSET + index * 8, stored);
                fai_drop(old);
            }
            return arr;
        }
        // Shared: copy the live elements with the one at `index` replaced. This is
        // a uniqueness-loss buffer duplication (O(length) work), counted so a
        // mutation driven through code that fails to keep the array unique is
        // observable even though it is a single allocation. A float array's
        // elements are raw bits (copied, not duped) and the new buffer is re-tagged.
        note_array_copy();
        let q = alloc_array(len, len);
        if is_float {
            stamp_float_array(q);
        }
        for i in 0..len {
            if i == index {
                write_i64(q, ARRAY_ELEMS_OFFSET + i * 8, stored);
            } else {
                let e = read_i64(p, ARRAY_ELEMS_OFFSET + i * 8);
                if !is_float {
                    fai_dup(e);
                }
                write_i64(q, ARRAY_ELEMS_OFFSET + i * 8, e);
            }
        }
        // Release this reference: drops the copied-out elements once (balancing the
        // dups) and the replaced old element once. A float array is a leaf, so this
        // only frees the old buffer.
        fai_drop(arr);
        from_obj(q)
    }
}

/// Appends `value`, consuming `arr` and `value`. The unique owner appends in place
/// when it has spare capacity and grows (reallocates) when full; a shared array is
/// copied with room for the new element.
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_push(arr: Value, value: Value) -> Value {
    // SAFETY: `arr` is a boxed array.
    unsafe {
        let len = array_len(arr);
        let cap = array_cap(arr);
        let p = as_obj(arr);
        let unique = rc_load(p) == 1;
        // A boxed-`Float` value identifies (and self-tags) an `Array Float`: store
        // the raw bits and release the transient box. Detected from the value (not
        // the array) so it works on the first push, when the array is still the
        // plain empty buffer; type safety guarantees an `Array Float` only ever
        // receives floats, so the tag is consistent across the array's life.
        let is_float = value_is_boxed_float(value);
        let stored = if is_float {
            let bits = read_i64(as_obj(value), FLOAT_VALUE_OFFSET);
            fai_drop(value);
            bits
        } else {
            value
        };
        if unique && len < cap {
            // In place: write the spare slot and bump the length.
            write_i64(p, ARRAY_ELEMS_OFFSET + len * 8, stored);
            write_u64(p, ARRAY_LEN_OFFSET, (len + 1) as u64);
            if is_float {
                stamp_float_array(p);
            }
            return arr;
        }
        let q = alloc_array(len + 1, grow_cap(cap, len + 1, MAX_ARRAY_CAPACITY));
        if is_float {
            stamp_float_array(q);
        }
        if unique {
            // Unique but full: move the elements into the larger buffer (no
            // dup/drop — ownership transfers, raw `f64` or boxed alike) and reclaim
            // the old memory directly.
            std::ptr::copy_nonoverlapping(
                p.add(ARRAY_ELEMS_OFFSET),
                q.add(ARRAY_ELEMS_OFFSET),
                len * 8,
            );
            write_i64(q, ARRAY_ELEMS_OFFSET + len * 8, stored);
            free_obj(p);
        } else {
            // Shared: copy the elements (a float array's raw bits are copied, not
            // duped; a boxed array's are duped — now shared with the original), then
            // release this reference (balancing the dups). A uniqueness-loss buffer
            // duplication (counted), as opposed to the unique-but-full grow above,
            // which is expected amortized growth.
            note_array_copy();
            for i in 0..len {
                let e = read_i64(p, ARRAY_ELEMS_OFFSET + i * 8);
                if !is_float {
                    fai_dup(e);
                }
                write_i64(q, ARRAY_ELEMS_OFFSET + i * 8, e);
            }
            write_i64(q, ARRAY_ELEMS_OFFSET + len * 8, stored);
            fai_drop(arr);
        }
        from_obj(q)
    }
}

// ---------------------------------------------------------------------------
// Reuse: reset a dead cell to a token, then build into it in place.
// ---------------------------------------------------------------------------

/// The null reuse token (a boxed-tagged zero; real object pointers are never
/// null), meaning "no cell to reuse — allocate fresh."
const NO_REUSE: Value = 0;

/// Maximum complete group of uniform slots that can transfer in one call.
pub const MAX_TRANSFER_FIELDS: usize = 8;

/// Consume an entire small data cell after loading its fields. A sole local
/// owner transfers all child references to the caller; no child scan is needed.
///
/// # Safety
/// `value` is an owned compact data cell with one to [`MAX_TRANSFER_FIELDS`]
/// uniform slots. The caller loaded every slot exactly once in order and must
/// not consume any of them until the transfer completes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_take_fields(value: Value) {
    // SAFETY: the caller transfers the complete cell as required by consume_fields.
    unsafe { consume_fields::<false>(value) };
}

/// Consume an entire small cell, retaining its storage as a reuse token when
/// unique. The ordinary reset contract applies to the returned token.
///
/// # Safety
/// The caller must meet the field-loading requirements of [`fai_take_fields`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_reset_fields(value: Value) -> Value {
    // SAFETY: both entries transfer the same fields and parent reference.
    unsafe { consume_fields::<true>(value) }
}

/// # Safety
/// The caller owns one parent reference and has loaded all of its compact
/// uniform fields as in [`fai_take_fields`]. A token owns only the storage.
#[inline(always)]
unsafe fn consume_fields<const RESET: bool>(value: Value) -> Value {
    let p = as_obj(value);
    // SAFETY: the owned reference protects both the header and all fields.
    unsafe {
        let header = header_word(p);
        let fields = ((header >> COMPACT_FIELDS_SHIFT) & 15) as usize;
        debug_assert!(header & COMPACT_DATA != 0 && (1..=MAX_TRANSFER_FIELDS).contains(&fields));
        debug_assert_eq!((header >> COMPACT_SCALARS_SHIFT) & 255, 0);
        if header & RC_STATE_MASK == 1 {
            // Only the shell is dead. A reset token retains the metadata, but
            // no operation may scan its former fields before reconstruction.
            if RESET {
                write_u64(p, RC_OFFSET, header & !RC_STATE_MASK);
                return value;
            }
            free_storage(p, COMPACT_FIELDS_OFFSET + fields * 8);
        } else if header & IMMORTAL_RC == 0 {
            // Acquire the children before relinquishing our parent reference:
            // another task can release its own alias during the operation.
            if fields <= 2 {
                fai_dup(read_i64(p, COMPACT_FIELDS_OFFSET));
                if fields == 2 {
                    fai_dup(read_i64(p, COMPACT_FIELDS_OFFSET + 8));
                }
            } else {
                for index in 0..fields {
                    fai_dup(read_i64(p, COMPACT_FIELDS_OFFSET + index * 8));
                }
            }
            if RESET {
                return fai_drop_reuse(value);
            }
            fai_drop(value);
        }
        // An immortal data cell owns only immediates and other permanent
        // values. Its fields already need no acquisition and its storage
        // cannot be reused.
        NO_REUSE
    }
}

/// Releases `v` for reuse. If `v` is the unique owner of a boxed object, releases
/// its reference-counted children (iteratively, like [`fai_drop`]) and returns the
/// object's raw memory as a reuse token **without freeing or untracking it**;
/// otherwise (shared, or an immediate) decrements as a normal drop would and
/// returns the null token. Consumes one reference of `v`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_drop_reuse(v: Value) -> Value {
    if !is_boxed(v) {
        return NO_REUSE;
    }
    let p = as_obj(v);
    // SAFETY: `p` is a live object pointer.
    unsafe {
        if rc_dec_is_dead(p) {
            // Release the children but keep `p`'s memory live (no `free_obj`);
            // `fai_reuse` rebuilds into it (resetting its count to a plain `1`, so a
            // recycled shared cell becomes single-threaded again — sound, since the
            // last reference means no other task can reach it).
            let header = header_word(p);
            if header & COMPACT_DATA != 0 {
                // The reset cell stays live throughout this bounded scan.
                // Child drops are iterative and never reset their descendants.
                let count = ((header >> COMPACT_FIELDS_SHIFT) & 15) as usize;
                let scalars = (header >> COMPACT_SCALARS_SHIFT) & 255;
                for index in (0..count).rev() {
                    if scalars & (1 << index) == 0 {
                        let value = read_i64(p, COMPACT_FIELDS_OFFSET + index * 8);
                        if is_boxed(value) {
                            fai_drop(value);
                        }
                    }
                }
            } else {
                release_reset_children(p);
            }
            return from_obj(p);
        }
    }
    NO_REUSE
}

/// Keep worklist storage outside the compact reset path.
///
/// # Safety
/// The dead parent retains its initialized fields until this scan finishes.
#[inline(never)]
unsafe fn release_reset_children(p: *mut u8) {
    let mut work = DropWork::new();
    // SAFETY: the reset owns the dead parent until reconstruction or discard.
    unsafe { scan_push(p, &mut work) };
    drain(&mut work);
}

/// Consume a token, returning compatible storage or releasing a size mismatch.
/// Compare physical bytes, since the old and new header layouts may differ.
///
/// # Safety
/// A non-null token must exclusively own a reset cell with its metadata intact.
#[inline]
unsafe fn take_reuse_storage(token: Value, size: usize) -> Option<*mut u8> {
    if token == NO_REUSE {
        return None;
    }
    let p = as_obj(token);
    // SAFETY: the reset preserved the old header and released all children.
    unsafe {
        if object_size(p) == size {
            return Some(p);
        }
        free_obj(p);
    }
    None
}

/// Builds a data value `{ tag, fields… }`, reusing `token`'s memory in place when
/// it is a non-null token of exactly the right size, otherwise allocating a fresh
/// object (and freeing a wrong-sized token). Ownership of the `fields` transfers
/// in.
///
/// # Safety
/// `fields` must point to `nfields` owned values; `token` is `0` or a token
/// returned by [`fai_drop_reuse`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_reuse(
    token: Value,
    tag: i64,
    nfields: i64,
    fields: *const i64,
) -> Value {
    // SAFETY: the shared descriptor marks all supplied fields as owned words.
    unsafe { fai_reuse_scalar(&FAI_DATA_DESC, token, tag, nfields, fields) }
}

/// Builds a data value carrying the per-shape descriptor `desc` (scalar bitmap),
/// reusing `token`'s memory in place when it is a non-null token of exactly the
/// right size, else allocating fresh. The scalar peer of [`fai_reuse`]: a reused
/// cell's descriptor is overwritten with `desc`, so a token from a differently
/// shaped (same-size) cell rebuilds correctly. Scalar slots in `fields` are raw
/// `f64` bits; uniform slots are owned values.
///
/// # Safety
/// As [`fai_reuse`]; `desc` is a valid `KIND_DATA` descriptor matching the layout.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_reuse_scalar(
    desc: *const Descriptor,
    token: Value,
    tag: i64,
    nfields: i64,
    fields: *const i64,
) -> Value {
    let n = usize::try_from(nfields).unwrap_or_else(|_| fai_allocation_size_panic());
    // SAFETY: the caller guarantees a valid data descriptor.
    let layout = DataLayout::new(tag, n, unsafe { desc_scalar_bitmap(desc) });
    // SAFETY: the caller supplies a null token or a reset object.
    if let Some(p) = unsafe { take_reuse_storage(token, layout.size) } {
        // SAFETY: the matching allocation holds the header and all `n` fields.
        unsafe {
            layout.initialize(p, desc, tag);
            for i in 0..n {
                write_i64(p, layout.fields_offset + i * 8, *fields.add(i));
            }
        }
        return from_obj(p);
    }
    // SAFETY: `fields` points to `n` words (owned unless scalar).
    unsafe { fai_make_data_scalar(desc, tag, nfields, fields) }
}

/// Frees a reuse token produced by [`fai_drop_reuse`] that no [`fai_reuse`] will
/// consume — reclaiming the held cell's memory — or a no-op on the null token
/// (the cell was shared, so nothing was reset). A non-null token is a reset cell's
/// memory: reference count zero with its children already released by
/// [`fai_drop_reuse`].
#[unsafe(no_mangle)]
pub extern "C" fn fai_free_reuse(token: Value) {
    if token != NO_REUSE {
        // SAFETY: a non-null token is a reset object's memory (rc 0, childless), so
        // its size header is valid and `free_obj` reclaims it correctly.
        unsafe { free_obj(token as usize as *mut u8) };
    }
}

// ---------------------------------------------------------------------------
// Integers.
// ---------------------------------------------------------------------------

/// Boxes an `i64` as a Fai `Int` value: immediate when it fits 63 bits, a heap
/// object otherwise.
#[unsafe(no_mangle)]
pub extern "C" fn fai_box_int(n: i64) -> Value {
    if fits_immediate(n) {
        return imm_int(n);
    }
    let p = alloc_obj(HEADER_SIZE + 8, &FAI_INT_DESC);
    // SAFETY: `p` has room for the value field.
    unsafe { write_i64(p, INT_VALUE_OFFSET, n) };
    from_obj(p)
}

/// Reads an `Int` value (immediate or boxed) as an `i64`.
fn unbox_int(v: Value) -> i64 {
    if is_boxed(v) {
        // SAFETY: a boxed `Int` has its value at `INT_VALUE_OFFSET`.
        unsafe { read_i64(as_obj(v), INT_VALUE_OFFSET) }
    } else {
        v >> 1
    }
}

macro_rules! int_binop {
    ($name:ident, $op:expr) => {
        /// Integer arithmetic primitive (operands consumed).
        #[unsafe(no_mangle)]
        pub extern "C" fn $name(a: Value, b: Value) -> Value {
            let f: fn(i64, i64) -> i64 = $op;
            let r = f(unbox_int(a), unbox_int(b));
            fai_drop(a);
            fai_drop(b);
            fai_box_int(r)
        }
    };
}

int_binop!(fai_int_add, |a, b| a.wrapping_add(b));
int_binop!(fai_int_sub, |a, b| a.wrapping_sub(b));
int_binop!(fai_int_mul, |a, b| a.wrapping_mul(b));

/// Integer division (operands consumed); aborts on division by zero.
#[unsafe(no_mangle)]
pub extern "C" fn fai_int_div(a: Value, b: Value) -> Value {
    let d = unbox_int(b);
    if d == 0 {
        fai_panic("integer division by zero");
    }
    let r = unbox_int(a).wrapping_div(d);
    fai_drop(a);
    fai_drop(b);
    fai_box_int(r)
}

/// Integer remainder (operands consumed); aborts on division by zero.
#[unsafe(no_mangle)]
pub extern "C" fn fai_int_rem(a: Value, b: Value) -> Value {
    let d = unbox_int(b);
    if d == 0 {
        fai_panic("integer remainder by zero");
    }
    let r = unbox_int(a).wrapping_rem(d);
    fai_drop(a);
    fai_drop(b);
    fai_box_int(r)
}

// Bitwise integer primitives (operands consumed). Shifts mask the amount to
// `0..63` so they are always well-defined; `fai_int_shr` is arithmetic
// (sign-extending) and `fai_int_shr_logical` is logical (zero-filling).
int_binop!(fai_int_and, |a, b| a & b);
int_binop!(fai_int_or, |a, b| a | b);
int_binop!(fai_int_xor, |a, b| a ^ b);
int_binop!(fai_int_shl, |a, b| ((a as u64) << ((b & 63) as u32)) as i64);
int_binop!(fai_int_shr, |a, b| a >> ((b & 63) as u32));
int_binop!(fai_int_shr_logical, |a, b| ((a as u64) >> ((b & 63) as u32)) as i64);

/// Bitwise complement (operand consumed): `complement 0 = -1`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_int_complement(a: Value) -> Value {
    let r = !unbox_int(a);
    fai_drop(a);
    fai_box_int(r)
}

/// Encodes a Rust `bool` as a Fai `Bool` immediate.
#[inline]
fn from_bool(b: bool) -> Value {
    imm_int(i64::from(b))
}

/// Boolean negation (operand consumed). `not true = false`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_not(b: Value) -> Value {
    let r = b == imm_int(0);
    fai_drop(b);
    from_bool(r)
}

macro_rules! int_cmp {
    ($name:ident, $op:tt) => {
        /// Integer comparison primitive, returning a `Bool` (operands consumed).
        #[unsafe(no_mangle)]
        pub extern "C" fn $name(a: Value, b: Value) -> Value {
            let r = unbox_int(a) $op unbox_int(b);
            fai_drop(a);
            fai_drop(b);
            from_bool(r)
        }
    };
}

int_cmp!(fai_int_lt, <);
int_cmp!(fai_int_le, <=);
int_cmp!(fai_int_gt, >);
int_cmp!(fai_int_ge, >=);

// ---------------------------------------------------------------------------
// Floats (always boxed, since immediates are reserved for `Int`/`Bool`/`Unit`).
// ---------------------------------------------------------------------------

/// Boxes an `f64` (given by its IEEE-754 bit pattern) as a Fai `Float` value.
#[unsafe(no_mangle)]
pub extern "C" fn fai_box_float(bits: i64) -> Value {
    let p = alloc_obj(HEADER_SIZE + 8, &FAI_FLOAT_DESC);
    // SAFETY: `p` has room for the value field.
    unsafe { write_i64(p, FLOAT_VALUE_OFFSET, bits) };
    from_obj(p)
}

/// Reads a boxed `Float`'s value.
fn unbox_float(v: Value) -> f64 {
    // SAFETY: `v` is a boxed `Float`.
    unsafe { f64::from_bits(read_u64(as_obj(v), FLOAT_VALUE_OFFSET)) }
}

macro_rules! float_binop {
    ($name:ident, $op:expr) => {
        /// Float arithmetic primitive (operands consumed).
        #[unsafe(no_mangle)]
        pub extern "C" fn $name(a: Value, b: Value) -> Value {
            let f: fn(f64, f64) -> f64 = $op;
            let r = f(unbox_float(a), unbox_float(b));
            fai_drop(a);
            fai_drop(b);
            fai_box_float(r.to_bits() as i64)
        }
    };
}

float_binop!(fai_float_add, |a, b| a + b);
float_binop!(fai_float_sub, |a, b| a - b);
float_binop!(fai_float_mul, |a, b| a * b);
float_binop!(fai_float_div, |a, b| a / b);

/// Negates a float by flipping its IEEE sign bit, preserving NaN payloads and
/// signed zero. Consumes the operand.
#[unsafe(no_mangle)]
pub extern "C" fn fai_float_neg(value: Value) -> Value {
    let bits = unbox_float(value).to_bits() ^ (1u64 << 63);
    fai_drop(value);
    fai_box_float(bits as i64)
}

macro_rules! float_cmp {
    ($name:ident, $op:tt) => {
        /// Float comparison primitive, returning a `Bool` (operands consumed).
        #[unsafe(no_mangle)]
        pub extern "C" fn $name(a: Value, b: Value) -> Value {
            let r = unbox_float(a).total_cmp(&unbox_float(b)) $op std::cmp::Ordering::Equal;
            fai_drop(a);
            fai_drop(b);
            from_bool(r)
        }
    };
}

float_cmp!(fai_float_lt, <);
float_cmp!(fai_float_le, <=);
float_cmp!(fai_float_gt, >);
float_cmp!(fai_float_ge, >=);

/// Square root (operand consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_sqrt(v: Value) -> Value {
    let r = unbox_float(v).sqrt();
    fai_drop(v);
    fai_box_float(r.to_bits() as i64)
}

/// Reinterprets an `Int`'s 64-bit pattern as a `Float` (operand consumed). The
/// inverse of [`fai_float_to_bits`]; lets any bit pattern (incl. NaN/inf) be
/// produced, which value generators rely on.
#[unsafe(no_mangle)]
pub extern "C" fn fai_float_from_bits(bits: Value) -> Value {
    let r = unbox_int(bits);
    fai_drop(bits);
    fai_box_float(r)
}

/// Reinterprets a `Float`'s IEEE-754 bits as an `Int` (operand consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_float_to_bits(v: Value) -> Value {
    let r = unbox_float(v).to_bits() as i64;
    fai_drop(v);
    fai_box_int(r)
}

/// Converts an `Int` to a `Float` (operand consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_int_to_float(n: Value) -> Value {
    #[allow(clippy::cast_precision_loss)]
    let r = unbox_int(n) as f64;
    fai_drop(n);
    fai_box_float(r.to_bits() as i64)
}

/// Converts a `Float` to an `Int` by truncation (operand consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_float_to_int(f: Value) -> Value {
    #[allow(clippy::cast_possible_truncation)]
    let r = unbox_float(f) as i64;
    fai_drop(f);
    fai_box_int(r)
}

/// Renders a `Float` as a `String` (operand consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_float_to_string(f: Value) -> Value {
    let result = make_string_with_ascii(format!("{:?}", unbox_float(f)).as_bytes(), true);
    fai_drop(f);
    result
}

/// Compares two unboxed `Float`s given by their IEEE-754 bit patterns, returning
/// an immediate `Int` `-1`/`0`/`1` by the IEEE-754 total order (matching the
/// structural [`fai_compare`] on boxed floats). Allocates nothing; used by the
/// inlined structural ordering of scalar unboxed floats.
#[unsafe(no_mangle)]
pub extern "C" fn fai_float_compare_bits(a: i64, b: i64) -> Value {
    let ord = f64::from_bits(a as u64).total_cmp(&f64::from_bits(b as u64));
    imm_int(match ord {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    })
}

// ---------------------------------------------------------------------------
// Chars. A Char is an immediate Unicode scalar value, encoded exactly like an
// Int (`code << 1 | 1`), so the Char/Int conversions are typed bitcasts.
// ---------------------------------------------------------------------------

/// Renders a `Char` as a one-character `String` (operand consumed; a Char is an
/// immediate, so there is nothing to release).
#[unsafe(no_mangle)]
pub extern "C" fn fai_char_to_string(c: Value) -> Value {
    let ch = char::from_u32((c >> 1) as u32).unwrap_or('\u{FFFD}');
    make_string(ch.encode_utf8(&mut [0u8; 4]).as_bytes())
}

/// A `Char`'s Unicode scalar value as an `Int`. Char and Int share the immediate
/// encoding, so this is the identity (the bits are already an `Int` immediate).
#[unsafe(no_mangle)]
pub extern "C" fn fai_char_to_code(c: Value) -> Value {
    debug_assert!(!is_boxed(c), "a Char is always an immediate");
    c
}

/// An `Int` code point as a `Char`. The caller guarantees a valid scalar value
/// (via `isValidCharCode`), which always fits the immediate, so this is the
/// identity (the bits are already a `Char` immediate).
#[unsafe(no_mangle)]
pub extern "C" fn fai_char_from_code(n: Value) -> Value {
    debug_assert!(!is_boxed(n), "a valid code point is always an immediate");
    n
}

/// Whether an `Int` is a Unicode scalar value (in range and not a surrogate),
/// returning a `Bool` (operand consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_is_valid_char_code(n: Value) -> Value {
    let code = unbox_int(n);
    let valid = u32::try_from(code).ok().and_then(char::from_u32).is_some();
    fai_drop(n);
    from_bool(valid)
}

// ---------------------------------------------------------------------------
// Strings.
// ---------------------------------------------------------------------------

/// Allocates a `String` object of `len` live bytes within `cap_bytes` of inline
/// capacity (rc = 1). The spare past `len` is left uninitialized, available for
/// in-place append (like an `Array`'s spare slots). `cap_bytes` must be at least
/// `len`. The allocation is rounded up to the heap alignment, so even a tight
/// string carries a few bytes of slack that its length never reflects.
fn alloc_string(len: usize, cap_bytes: usize) -> *mut u8 {
    alloc_string_with_ascii(len, cap_bytes, false)
}

fn alloc_string_with_ascii(len: usize, cap_bytes: usize, ascii: bool) -> *mut u8 {
    debug_assert!(cap_bytes >= len);
    let size = checked_buffer_size(STRING_BYTES_OFFSET, cap_bytes, 1)
        .unwrap_or_else(|| fai_allocation_size_panic());
    let descriptor = if ascii { &FAI_ASCII_STRING_DESC } else { &FAI_STRING_DESC };
    let p = alloc_obj(size, descriptor);
    // SAFETY: `p` has room for the length field and `cap_bytes` content bytes.
    unsafe { write_u64(p, STRING_LEN_OFFSET, len as u64) };
    p
}

/// Allocates a tight `String` object from `bytes` (rc = 1).
fn make_string(bytes: &[u8]) -> Value {
    make_string_with_ascii(bytes, bytes.is_ascii())
}

fn make_string_with_ascii(bytes: &[u8], ascii: bool) -> Value {
    debug_assert!(!ascii || bytes.is_ascii());
    let len = bytes.len();
    let p = alloc_string_with_ascii(len, len, ascii);
    // SAFETY: `p` has room for `len` content bytes.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.add(STRING_BYTES_OFFSET), len) };
    from_obj(p)
}

/// Updates the ASCII fact of a private or uniquely owned inline String.
///
/// # Safety
/// `p` is a writable inline String; `ascii` implies all its live bytes are ASCII.
#[inline]
unsafe fn set_string_ascii(p: *mut u8, ascii: bool) {
    let descriptor =
        if ascii { &raw const FAI_ASCII_STRING_DESC } else { &raw const FAI_STRING_DESC };
    // SAFETY: both descriptors describe the same inline layout and String kind.
    unsafe { write_ptr(p, DESC_OFFSET, descriptor.cast()) };
}

/// Reads a String's conservative ASCII fact, following at most one slice base.
///
/// # Safety
/// `value` is a live String. A slice's base is an inline String retained by it.
#[inline]
unsafe fn string_is_ascii(value: Value) -> bool {
    // SAFETY: String and slice descriptors/fields are initialized and live.
    unsafe {
        let p = as_obj(value);
        let descriptor = obj_descriptor(p);
        if std::ptr::eq(descriptor, &raw const FAI_ASCII_STRING_DESC) {
            true
        } else if desc_kind(descriptor) == KIND_STRING_SLICE {
            let base = as_obj(read_i64(p, SLICE_BASE_OFFSET));
            std::ptr::eq(obj_descriptor(base), &raw const FAI_ASCII_STRING_DESC)
        } else {
            false
        }
    }
}

/// Whether `kind` is one of the two `String` representations — an inline string or
/// a borrowing slice — which compare and order by content regardless of layout.
fn is_string_kind(kind: u64) -> bool {
    kind == KIND_STRING || kind == KIND_STRING_SLICE
}

/// Whether `v` is a borrowing substring view rather than an inline `String`.
///
/// # Safety
/// `v` is a boxed string-like value (an inline `String` or a slice).
unsafe fn is_string_slice(v: Value) -> bool {
    // SAFETY: `v` is a live boxed value with a valid descriptor.
    unsafe { desc_kind(obj_descriptor(as_obj(v))) == KIND_STRING_SLICE }
}

/// Borrows a boxed string value as a byte slice: an inline `String`'s own bytes,
/// or, for a borrowing slice, the viewed window of its (inline) base's bytes. The
/// byte length is at `STRING_LEN_OFFSET` for both representations.
unsafe fn string_bytes<'a>(v: Value) -> &'a [u8] {
    let p = as_obj(v);
    // SAFETY: `v` is a boxed string-like value; its length is inline at
    // `STRING_LEN_OFFSET`, and a slice's base is an inline string.
    unsafe {
        let len = read_u64(p, STRING_LEN_OFFSET) as usize;
        if desc_kind(obj_descriptor(p)) == KIND_STRING_SLICE {
            let base = as_obj(read_i64(p, SLICE_BASE_OFFSET));
            let off = read_u64(p, SLICE_OFFSET_OFFSET) as usize;
            std::slice::from_raw_parts(base.add(STRING_BYTES_OFFSET + off), len)
        } else {
            std::slice::from_raw_parts(p.add(STRING_BYTES_OFFSET), len)
        }
    }
}

/// A boxed `String`'s inline byte capacity (the content bytes the allocation can
/// hold), derived from its size header. Bytes `0..length` are live; the rest is
/// spare for in-place append.
///
/// # Safety
/// `v` is a boxed `String`.
unsafe fn string_cap(v: Value) -> usize {
    // SAFETY: a boxed string stores its allocation size in the header.
    let size = unsafe { read_u64(as_obj(v), SIZE_OFFSET) } as usize;
    size - STRING_BYTES_OFFSET
}

// Strings and Bytes have the same header and byte alignment. Do not
// allocate an independent mapping just to reserve unused append space.
fn grow_byte_capacity(capacity: usize, length: usize) -> usize {
    const LAST_SMALL: usize = large_pages::THRESHOLD - ALIGN - STRING_BYTES_OFFSET;
    const MAX: usize = MAX_ALLOCATION_SIZE - STRING_BYTES_OFFSET;
    debug_assert!(length > capacity);
    if length <= LAST_SMALL {
        grow_cap(capacity, length, LAST_SMALL)
    } else if capacity == LAST_SMALL {
        // Resume the usual doubling sequence after the boundary stop.
        // Doubling a truncated capacity would miss later powers of two.
        grow_cap(large_pages::THRESHOLD * 2, length, MAX)
    } else {
        grow_cap(capacity, length, MAX)
    }
}

/// Concatenates two `String`s (both operands consumed). When the left operand is
/// uniquely owned this appends in place — into its spare capacity, or, when full,
/// into a freshly grown (doubled) buffer whose old memory is then reclaimed — so
/// building a string by repeated concatenation onto a unique accumulator is
/// amortized O(total length) rather than re-copying the whole accumulator at each
/// step. A *shared* left operand is forked into a fresh tight buffer (a
/// uniqueness-loss copy), or prepended into a fitting unique inline right buffer.
/// Concatenation with the empty string returns the other operand without copying.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_concat(a: Value, b: Value) -> Value {
    concat_strings(a, &[], b)
}

/// Append a delimited String in a single growth step. The prefix is owned;
/// all three appended pieces are borrowed for the duration of this call.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_append_between(
    prefix: Value,
    opening: Value,
    text: Value,
    closing: Value,
) -> Value {
    // SAFETY: all operands are live Strings. An independent owner retains
    // each borrowed input, including a view's underlying buffer. Thus a
    // uniquely owned inline prefix is disjoint from the three source ranges.
    unsafe {
        let p = as_obj(prefix);
        let length = read_u64(p, STRING_LEN_OFFSET) as usize;
        let left = string_bytes(opening);
        let middle = string_bytes(text);
        let right = string_bytes(closing);
        let need = length
            .checked_add(left.len())
            .and_then(|n| n.checked_add(middle.len()))
            .and_then(|n| n.checked_add(right.len()))
            .unwrap_or_else(|| fai_allocation_size_panic());
        let ascii = string_is_ascii(prefix)
            && string_is_ascii(opening)
            && string_is_ascii(text)
            && string_is_ascii(closing);
        let unique = !is_string_slice(prefix) && rc_load(p) == 1;
        let target = if unique && need <= string_cap(prefix) {
            p
        } else {
            let capacity = if unique {
                grow_byte_capacity(string_cap(prefix), need)
            } else {
                if length != 0 {
                    note_string_copy();
                }
                need
            };
            let fresh = alloc_string_with_ascii(need, capacity, ascii);
            std::ptr::copy_nonoverlapping(
                string_bytes(prefix).as_ptr(),
                fresh.add(STRING_BYTES_OFFSET),
                length,
            );
            fresh
        };
        let out = target.add(STRING_BYTES_OFFSET + length);
        let tail = out.add(left.len() + middle.len());
        if left.len() == 1 && right.len() == 1 {
            out.write(left[0]);
            tail.write(right[0]);
        } else {
            std::ptr::copy_nonoverlapping(left.as_ptr(), out, left.len());
            std::ptr::copy_nonoverlapping(right.as_ptr(), tail, right.len());
        }
        std::ptr::copy_nonoverlapping(middle.as_ptr(), out.add(left.len()), middle.len());
        if target == p {
            write_u64(p, STRING_LEN_OFFSET, need as u64);
            set_string_ascii(p, ascii);
        } else {
            fai_drop(prefix);
        }
        from_obj(target)
    }
}

/// Append an Int and suffix to a String, consuming all three uniform operands.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_append_int(prefix: Value, n: Value, suffix: Value) -> Value {
    let integer = unbox_int(n);
    fai_drop(n);
    fai_string_append_int_raw(prefix, integer, suffix)
}

/// Append a raw Int and a suffix, consuming both Strings. The digits stay
/// on the stack until the destination has room for the complete append.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_append_int_raw(prefix: Value, n: i64, suffix: Value) -> Value {
    let mut buffer = [0u8; 20];
    concat_strings(prefix, decimal_bytes(n, &mut buffer), suffix)
}

/// Render an integer between borrowed literal Strings for an immediate reader.
/// The frame owns the result. Its count disables ordinary heap reclamation.
///
/// # Safety
/// `slot` is exclusive, eight-byte aligned storage for [`DECIMAL_SLOT_BYTES`]
/// bytes, disjoint from both valid Strings. Neither the String nor any view
/// of it may survive a slot overwrite or the end of this frame.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_format_int_in_slot(
    slot: *mut u8,
    prefix: Value,
    number: i64,
    suffix: Value,
) {
    let mut buffer = [0; 20];
    let digits = decimal_bytes(number, &mut buffer);
    // SAFETY: inline Strings and views store their byte length at the same
    // offset. Both inputs stay live and disjoint from the destination. The
    // combined literal limit leaves room for every signed decimal.
    unsafe {
        let left = read_u64(as_obj(prefix), STRING_LEN_OFFSET) as usize;
        let right = read_u64(as_obj(suffix), STRING_LEN_OFFSET) as usize;
        if left > DECIMAL_LITERAL_BYTES || right > DECIMAL_LITERAL_BYTES - left {
            fai_allocation_size_panic();
        }
        let len = left + digits.len() + right;
        write_u64(slot, RC_OFFSET, IMMORTAL_RC);
        write_u64(slot, SIZE_OFFSET, DECIMAL_SLOT_BYTES as u64);
        write_u64(slot, STRING_LEN_OFFSET, len as u64);
        let out = slot.add(STRING_BYTES_OFFSET);
        // A bare Int.toString needs only the digit copy. An empty input
        // contributes no non-ASCII bytes, even if its descriptor is general.
        let mut ascii = true;
        if left != 0 {
            ascii = string_is_ascii(prefix);
            std::ptr::copy_nonoverlapping(string_bytes(prefix).as_ptr(), out, left);
        }
        std::ptr::copy_nonoverlapping(digits.as_ptr(), out.add(left), digits.len());
        if right != 0 {
            ascii = ascii && string_is_ascii(suffix);
            std::ptr::copy_nonoverlapping(
                string_bytes(suffix).as_ptr(),
                out.add(left + digits.len()),
                right,
            );
        }
        set_string_ascii(slot, ascii);
    }
}

// The optional decimal bytes are ASCII scratch storage independent of both
// operands. Inline the empty case so ordinary concatenation has two copies.
#[inline(always)]
fn concat_strings(a: Value, digits: &[u8], b: Value) -> Value {
    debug_assert!(digits.is_ascii());
    // SAFETY: `a` and `b` are boxed `String`s (guaranteed by typing). A uniquely
    // owned left operand is a distinct allocation from `b` (aliasing would make it
    // shared, rc != 1), so the in-place append never overlaps `b`.
    unsafe {
        let (pa, pb) = (as_obj(a), as_obj(b));
        let la = read_u64(pa, STRING_LEN_OFFSET) as usize;
        let lb = read_u64(pb, STRING_LEN_OFFSET) as usize;

        // Empty operand: the result is the other operand (release the empty one).
        if lb == 0 && digits.is_empty() {
            fai_drop(b);
            return a;
        }
        if la == 0 && digits.is_empty() {
            fai_drop(a);
            return b;
        }
        let a_ascii = string_is_ascii(a);
        let b_ascii = string_is_ascii(b);
        let ascii = a_ascii && b_ascii;

        // Both operands' bytes, resolved uniformly (either may be a slice view).
        let (a_ptr, b_ptr) = (string_bytes(a).as_ptr(), string_bytes(b).as_ptr());
        let prefix = la.checked_add(digits.len()).unwrap_or_else(|| fai_allocation_size_panic());
        let need = prefix.checked_add(lb).unwrap_or_else(|| fai_allocation_size_panic());
        // In place only when the left operand is an inline, uniquely-owned buffer
        // with spare capacity: a slice views a shared base and owns no extensible
        // buffer, so it can never be appended into.
        let inline_unique = !is_string_slice(a) && rc_load(pa) == 1;
        if inline_unique && need <= string_cap(a) {
            // Append `b`'s bytes after `a`'s and bump the length — no allocation,
            // `a`'s bytes not re-copied.
            let dest = pa.add(STRING_BYTES_OFFSET);
            std::ptr::copy_nonoverlapping(digits.as_ptr(), dest.add(la), digits.len());
            std::ptr::copy_nonoverlapping(b_ptr, dest.add(prefix), lb);
            write_u64(pa, STRING_LEN_OFFSET, need as u64);
            if a_ascii && !b_ascii {
                set_string_ascii(pa, false);
            }
            fai_drop(b);
            return a;
        }

        if !is_string_slice(b) && rc_load(pb) == 1 && need <= string_cap(b) {
            // A unique right buffer cannot overlap the left value, including a
            // left slice (such a slice would retain this buffer). Shift its own
            // bytes with memmove semantics, then place the prefix in the gap.
            let bytes = pb.add(STRING_BYTES_OFFSET);
            std::ptr::copy(bytes, bytes.add(prefix), lb);
            std::ptr::copy_nonoverlapping(a_ptr, bytes, la);
            std::ptr::copy_nonoverlapping(digits.as_ptr(), bytes.add(la), digits.len());
            write_u64(pb, STRING_LEN_OFFSET, need as u64);
            if b_ascii && !a_ascii {
                set_string_ascii(pb, false);
            }
            fai_drop(a);
            return b;
        }

        let q = if inline_unique {
            // Expected growth of an owned buffer does not count as a shared copy.
            alloc_string_with_ascii(need, grow_byte_capacity(string_cap(a), need), ascii)
        } else {
            // Shared, or a slice (which never owns extensible capacity): fork a
            // fresh tight buffer. A uniqueness-loss copy (counted).
            if la != 0 {
                note_string_copy();
            }
            alloc_string_with_ascii(need, need, ascii)
        };
        let dest = q.add(STRING_BYTES_OFFSET);
        std::ptr::copy_nonoverlapping(a_ptr, dest, la);
        std::ptr::copy_nonoverlapping(digits.as_ptr(), dest.add(la), digits.len());
        std::ptr::copy_nonoverlapping(b_ptr, dest.add(prefix), lb);
        if inline_unique {
            // Ownership of `a`'s bytes moved into `q`; reclaim its old memory
            // directly (no child scan — an inline string is a leaf).
            free_obj(pa);
        } else {
            // Drop the old left: a shared inline operand decrements; a slice's drop
            // also releases its base child.
            fai_drop(a);
        }
        fai_drop(b);
        from_obj(q)
    }
}

/// The smallest piece (in bytes) worth a borrowing view: below this a copy is
/// cheaper than a view header plus the base it pins.
const SLICE_MIN_VIEW_BYTES: usize = 32;
/// A piece is viewed only when it is at least `1 / SLICE_VIEW_RATIO` of its base,
/// so a viewed piece retains at most `SLICE_VIEW_RATIO`× its own bytes; a small
/// piece of a large base is copied (never pinning it).
const SLICE_VIEW_RATIO: usize = 4;

/// Whether a `byte_len`-byte piece of a `base_byte_len`-byte base should be a
/// borrowing view (large enough, both absolutely and as a fraction of the base)
/// rather than an owned copy.
fn should_view(byte_len: usize, base_byte_len: usize) -> bool {
    byte_len >= SLICE_MIN_VIEW_BYTES && byte_len.saturating_mul(SLICE_VIEW_RATIO) >= base_byte_len
}

/// The byte offset of the `char_idx`-th character of `s`, clamped to `[0, len]`
/// (an index at or past the character count yields the byte length; a negative
/// index yields 0). Used to turn the char-indexed slice API into a byte range.
fn char_byte_offset(s: &str, char_idx: i64) -> usize {
    if char_idx <= 0 {
        return 0;
    }
    let index = usize::try_from(char_idx).unwrap_or(usize::MAX).min(s.len());
    // A character count cannot exceed its byte count. Before a non-ASCII byte,
    // character and byte indices coincide; validate that prefix in wide chunks.
    if index == s.len() || s.as_bytes()[..index].is_ascii() {
        return index;
    }
    // A prefix of at most k bytes cannot contain more than k scalars.
    // Count whole scalars in those bytes in bulk, stopping on a boundary.
    // Even for four-byte scalars each iteration removes roughly a quarter
    // of the remaining distance, without rescanning any counted prefix.
    let mut remaining = index;
    let mut offset = 0;
    while remaining >= 32 {
        let rest = &s[offset..];
        if remaining >= rest.len() {
            return s.len();
        }
        let bytes = rest.floor_char_boundary(remaining);
        remaining -= rest[..bytes].chars().count();
        offset += bytes;
    }
    s[offset..].char_indices().nth(remaining).map_or(s.len(), |(i, _)| offset + i)
}

/// Resolves a clamped scalar index, using the stored ASCII fact when available.
///
/// # Safety
/// `value` is a live String with valid UTF-8 bytes.
unsafe fn string_char_offset(value: Value, index: i64) -> usize {
    // SAFETY: the fact applies to the complete live String or slice window.
    unsafe {
        if string_is_ascii(value) {
            let length = read_u64(as_obj(value), STRING_LEN_OFFSET) as usize;
            usize::try_from(index.max(0)).unwrap_or(usize::MAX).min(length)
        } else {
            char_byte_offset(string_str(value), index)
        }
    }
}

/// Builds a borrowing slice viewing `byte_len` bytes of `base` from byte offset
/// `byte_off`. `base` is **borrowed**: the slice takes its own reference to the
/// inline base it ends up viewing. Slicing a slice flattens to the underlying
/// inline base (adding the offsets), so a slice's base is always an inline
/// `String` and [`string_bytes`] never recurses. Counts one view.
///
/// # Safety
/// `base` is a boxed string-like value; `byte_off + byte_len` is within its bytes.
unsafe fn make_string_slice(base: Value, byte_off: usize, byte_len: usize) -> Value {
    note_string_view();
    // SAFETY: `base` is string-like; a slice's base field is an inline string.
    unsafe {
        let (inline_base, total_off) = if is_string_slice(base) {
            let pb = as_obj(base);
            (read_i64(pb, SLICE_BASE_OFFSET), read_u64(pb, SLICE_OFFSET_OFFSET) as usize + byte_off)
        } else {
            (base, byte_off)
        };
        fai_dup(inline_base); // the slice holds its own reference to the inline base
        let p = alloc_obj(SLICE_OFFSET_OFFSET + 8, &FAI_STRING_SLICE_DESC);
        write_u64(p, STRING_LEN_OFFSET, byte_len as u64);
        write_i64(p, SLICE_BASE_OFFSET, inline_base);
        write_u64(p, SLICE_OFFSET_OFFSET, total_off as u64);
        from_obj(p)
    }
}

/// Builds the `byte_off..byte_off+byte_len` piece of `base` (borrowed): a borrowing
/// view when the piece is large relative to the ultimate inline base, else an owned
/// copy. The retention ratio is measured against the inline base that a view would
/// pin, so slicing an existing slice does not view a tiny window of a huge buffer.
///
/// # Safety
/// `base` is a boxed string-like value; the byte range is within its bytes.
unsafe fn make_piece(base: Value, byte_off: usize, byte_len: usize) -> Value {
    // SAFETY: `base` is string-like; the range is valid.
    unsafe {
        if byte_off == 0 && byte_len == string_bytes(base).len() {
            return fai_dup(base);
        }
        let inline_base_len = if is_string_slice(base) {
            read_u64(as_obj(read_i64(as_obj(base), SLICE_BASE_OFFSET)), STRING_LEN_OFFSET) as usize
        } else {
            read_u64(as_obj(base), STRING_LEN_OFFSET) as usize
        };
        if should_view(byte_len, inline_base_len) {
            make_string_slice(base, byte_off, byte_len)
        } else {
            make_string(&string_bytes(base)[byte_off..byte_off + byte_len])
        }
    }
}

/// `String.substring`: the `len`-character substring of `s` starting at character
/// `start` (both clamped). A large piece is a borrowing view; a small one is
/// copied. Operand `s` consumed.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_substring(start: Value, len: Value, s: Value) -> Value {
    let (cstart, clen) = (unbox_int(start), unbox_int(len));
    fai_drop(start);
    fai_drop(len);
    fai_string_substring_raw(cstart, clen, s)
}

/// Slice an owned String at signed scalar offsets, without boxing the indices.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_substring_raw(start: i64, len: i64, s: Value) -> Value {
    let first = start.max(0);
    let end = start.saturating_add(len).max(first);
    // SAFETY: `s` is a boxed string-like value of valid UTF-8.
    unsafe {
        let text = string_str(s);
        let (b0, b1) = if string_is_ascii(s) {
            let clamp = |n: i64| usize::try_from(n).unwrap_or(usize::MAX).min(text.len());
            (clamp(first), clamp(end))
        } else {
            // The second boundary is relative to the first. Negative starts
            // still count toward the requested length before clamping.
            let b0 = char_byte_offset(text, first);
            (b0, b0 + char_byte_offset(&text[b0..], end - first))
        };
        if b0 == 0 && b1 == text.len() {
            return s; // the whole string: hand the operand back
        }
        let piece = make_piece(s, b0, b1 - b0);
        fai_drop(s);
        piece
    }
}

/// `String.take`: the first `n` characters of `s` (a large prefix is a view, a
/// small one is copied). Operand consumed.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_take(n: Value, s: Value) -> Value {
    let count = unbox_int(n);
    fai_drop(n);
    fai_string_take_raw(count, s)
}

/// Take a scalar-counted prefix, consuming the String and taking a raw count.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_take_raw(count: i64, s: Value) -> Value {
    // SAFETY: `s` is a boxed string-like value of valid UTF-8.
    unsafe {
        let end = string_char_offset(s, count);
        if end >= string_bytes(s).len() {
            return s; // n >= length: the whole string
        }
        let piece = make_piece(s, 0, end);
        fai_drop(s);
        piece
    }
}

/// `String.drop`: all but the first `n` characters of `s` (the kept suffix is a
/// view when large). Operand consumed.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_drop(n: Value, s: Value) -> Value {
    let count = unbox_int(n);
    fai_drop(n);
    fai_string_drop_raw(count, s)
}

/// Drop a scalar-counted prefix, consuming the String and taking a raw count.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_drop_raw(count: i64, s: Value) -> Value {
    // SAFETY: `s` is a boxed string-like value of valid UTF-8.
    unsafe {
        let total = string_bytes(s).len();
        let start = string_char_offset(s, count);
        if start == 0 {
            return s; // n <= 0: drop nothing
        }
        if start >= total {
            fai_drop(s);
            return make_string(b""); // n >= length: dropped everything
        }
        let piece = make_piece(s, start, total - start);
        fai_drop(s);
        piece
    }
}

// Each non-leading group has two digits, including leading zeroes. Keep
// the table in byte order so a pair copy is independent of endianness.
const DIGIT_PAIRS: [[u8; 2]; 100] = {
    let mut pairs = [[0; 2]; 100];
    let mut i = 0;
    while i < pairs.len() {
        pairs[i] = [b'0' + (i / 10) as u8, b'0' + (i % 10) as u8];
        i += 1;
    }
    pairs
};

// At most nineteen decimal digits and a sign, including i64::MIN.
fn decimal_bytes(integer: i64, buffer: &mut [u8; 20]) -> &[u8] {
    let mut magnitude = integer.unsigned_abs();
    let mut start = buffer.len();
    while magnitude >= 100 {
        start -= 2;
        buffer[start..start + 2].copy_from_slice(&DIGIT_PAIRS[(magnitude % 100) as usize]);
        magnitude /= 100;
    }
    if magnitude < 10 {
        start -= 1;
        buffer[start] = b'0' + magnitude as u8;
    } else {
        start -= 2;
        buffer[start..start + 2].copy_from_slice(&DIGIT_PAIRS[magnitude as usize]);
    }
    if integer < 0 {
        start -= 1;
        buffer[start] = b'-';
    }
    &buffer[start..]
}

/// Renders an `Int` as a `String` (operand consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_int_to_string(n: Value) -> Value {
    let result = fai_int_to_string_raw(unbox_int(n));
    fai_drop(n);
    result
}

/// Render a raw signed Int in decimal without an input box.
#[unsafe(no_mangle)]
pub extern "C" fn fai_int_to_string_raw(n: i64) -> Value {
    let mut buffer = [0u8; 20];
    make_string_with_ascii(decimal_bytes(n, &mut buffer), true)
}

/// Borrows a boxed `String` as a `&str` (the bytes are valid UTF-8 by typing).
unsafe fn string_str<'a>(v: Value) -> &'a str {
    // SAFETY: `v` is a boxed `String` of valid UTF-8.
    unsafe { std::str::from_utf8_unchecked(string_bytes(v)) }
}

/// The number of Unicode scalar values in a `String` (operand consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_length(s: Value) -> Value {
    let n = fai_string_length_borrowed(s);
    fai_drop(s);
    n
}

/// The number of Unicode scalar values in a `String`, *borrowing* the operand
/// (the caller releases it at its last use).
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_length_borrowed(s: Value) -> Value {
    // SAFETY: the descriptor's ASCII fact implies scalar count equals byte count.
    let n = unsafe {
        if string_is_ascii(s) {
            read_u64(as_obj(s), STRING_LEN_OFFSET) as usize
        } else {
            string_str(s).chars().count()
        }
    };
    imm_int(i64::try_from(n).unwrap_or(i64::MAX))
}

/// Read a UTF-8 byte at a zero-based byte offset or -1 outside the String.
/// Borrow the String, consuming the signed index.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_byte_at_borrowed(s: Value, index: Value) -> Value {
    let offset = usize::try_from(unbox_int(index)).ok();
    fai_drop(index);
    // SAFETY: the caller retains the String and any slice base for the read.
    let bytes = unsafe { string_bytes(s) };
    imm_int(offset.and_then(|i| bytes.get(i)).map_or(-1, |&b| i64::from(b)))
}

/// Read a UTF-8 byte at a signed byte offset, consuming both operands.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_byte_at(s: Value, index: Value) -> Value {
    let byte = fai_string_byte_at_borrowed(s, index);
    fai_drop(s);
    byte
}

/// Borrow a String and find the first matching byte from a clamped start.
/// Return its byte length for a missing or out-of-range delimiter.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_byte_end_raw(s: Value, start: i64, byte: i64) -> i64 {
    // SAFETY: the caller retains the String and any backing slice for this scan.
    let text = unsafe { string_bytes(s) };
    let length = text.len() as i64;
    let start = start.clamp(0, length) as usize;
    let Ok(byte) = u8::try_from(byte) else { return length };
    memchr::memchr(byte, &text[start..]).map_or(length, |n| (start + n) as i64)
}

/// Borrow the String and consume both uniform integer operands.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_byte_end_borrowed(s: Value, start: Value, byte: Value) -> Value {
    let end = fai_string_byte_end_raw(s, unbox_int(start), unbox_int(byte));
    fai_drop(start);
    fai_drop(byte);
    fai_box_int(end)
}

/// Find a byte delimiter, consuming all operands.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_byte_end(s: Value, start: Value, byte: Value) -> Value {
    let end = fai_string_byte_end_borrowed(s, start, byte);
    fai_drop(s);
    end
}

/// Uppercases a `String` (operand consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_to_upper(s: Value) -> Value {
    let result = fai_to_upper_borrowed(s);
    fai_drop(s);
    result
}

/// Uppercases a `String`, *borrowing* the operand (the caller releases it).
#[unsafe(no_mangle)]
pub extern "C" fn fai_to_upper_borrowed(s: Value) -> Value {
    // SAFETY: `s` is a boxed `String`.
    let out = unsafe { string_str(s) }.to_uppercase();
    make_string(out.as_bytes())
}

/// Lowercases a `String` (operand consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_to_lower(s: Value) -> Value {
    let result = fai_to_lower_borrowed(s);
    fai_drop(s);
    result
}

/// Lowercases a `String`, *borrowing* the operand (the caller releases it).
#[unsafe(no_mangle)]
pub extern "C" fn fai_to_lower_borrowed(s: Value) -> Value {
    // SAFETY: the borrowed String and its backing storage remain live.
    let bytes = unsafe { string_bytes(s) };
    if bytes.is_ascii() {
        if !bytes.iter().any(u8::is_ascii_uppercase) {
            return fai_dup(s);
        }
        let output = alloc_string_with_ascii(bytes.len(), bytes.len(), true);
        for (index, byte) in bytes.iter().enumerate() {
            // SAFETY: ASCII case conversion preserves length, and every output
            // byte is initialized before the resulting String is published.
            unsafe { output.add(STRING_BYTES_OFFSET + index).write(byte.to_ascii_lowercase()) };
        }
        return from_obj(output);
    }
    // SAFETY: `s` is a boxed `String`.
    let out = unsafe { string_str(s) }.to_lowercase();
    make_string(out.as_bytes())
}

/// Trims leading and trailing ASCII whitespace from a `String` (consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_trim(s: Value) -> Value {
    let result = fai_trim_borrowed(s);
    fai_drop(s);
    result
}

/// Trims a `String`, *borrowing* the operand (the caller releases it).
#[unsafe(no_mangle)]
pub extern "C" fn fai_trim_borrowed(s: Value) -> Value {
    // SAFETY: `s` is a boxed `String`.
    let source = unsafe { string_str(s) };
    let trimmed = source.trim();
    let offset = trimmed.as_ptr() as usize - source.as_ptr() as usize;
    // SAFETY: trim returns a scalar-boundary substring of this live String.
    unsafe { make_piece(s, offset, trimmed.len()) }
}

/// Whether `s` contains `needle` as a substring (both consumed) — a `Bool`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_contains(s: Value, needle: Value) -> Value {
    // SAFETY: both are boxed `String`s.
    let found = unsafe { string_str(s).contains(string_str(needle)) };
    fai_drop(s);
    fai_drop(needle);
    from_bool(found)
}

/// Whether `s` contains `needle`, *borrowing* both operands (the caller releases
/// them at their last use).
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_contains_borrowed(s: Value, needle: Value) -> Value {
    // SAFETY: both are boxed `String`s.
    let found = unsafe { string_str(s).contains(string_str(needle)) };
    from_bool(found)
}

/// First Unicode-scalar index of `needle` in `s`, or -1 when absent. Both
/// operands are borrowed; finding an empty needle yields index zero.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_find_borrowed(needle: Value, s: Value) -> Value {
    // SAFETY: both operands are live Strings. A single-byte UTF-8 needle
    // is ASCII, so its first byte match is always a scalar boundary.
    let index = unsafe {
        let text = string_str(s);
        let pattern = string_str(needle);
        let offset = match pattern.as_bytes() {
            [byte] => memchr::memchr(*byte, text.as_bytes()),
            _ => text.find(pattern),
        };
        offset.map(|i| if string_is_ascii(s) { i } else { text[..i].chars().count() })
    };
    make_int(index.map_or(-1, |value| value as i64))
}

/// Consuming ABI for the first-substring index operation.
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_find(needle: Value, s: Value) -> Value {
    let result = fai_string_find_borrowed(needle, s);
    fai_drop(needle);
    fai_drop(s);
    result
}

/// Builds a Fai `Array` value from owned string pieces, packed contiguously.
fn array_of_strings(pieces: &[Value]) -> Value {
    let n = pieces.len();
    let p = alloc_array(n, n);
    // SAFETY: `p` has room for `n` element slots; ownership of each piece transfers.
    unsafe {
        for (i, &piece) in pieces.iter().enumerate() {
            write_i64(p, ARRAY_ELEMS_OFFSET + i * 8, piece);
        }
    }
    from_obj(p)
}

/// The owned string pieces of `s` split on `sep` (both borrowed). Each piece is
/// built with [`make_piece`] — a borrowing view sharing `s`'s buffer when it is
/// large enough, an owned copy otherwise — so splitting into a few large pieces
/// avoids copying their bytes (many small pieces, e.g. words, fall below the
/// threshold and are copied). Shared by the `List`- and `Array`-returning splits.
///
/// # Safety
/// `sep` and `s` are boxed string-like values; the computed piece byte ranges lie
/// within `s`'s bytes.
unsafe fn split_pieces(sep: Value, s: Value) -> Vec<Value> {
    // SAFETY: the caller guarantees both are boxed string-like values.
    unsafe {
        let (sep_s, src) = (string_str(sep), string_str(s));
        if sep_s.is_empty() {
            // Each character is its own piece (always tiny, hence copied).
            src.char_indices().map(|(i, c)| make_piece(s, i, c.len_utf8())).collect()
        } else {
            // The spans between (and around) the separators, by byte offset.
            let mut pieces = Vec::new();
            let mut start = 0;
            for (idx, _) in src.match_indices(sep_s) {
                pieces.push(make_piece(s, start, idx - start));
                start = idx + sep_s.len();
            }
            pieces.push(make_piece(s, start, src.len() - start));
            pieces
        }
    }
}

/// Splits `s` on the separator `sep` into a `List String` (both consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_split(sep: Value, s: Value) -> Value {
    let list = fai_string_split_borrowed(sep, s);
    fai_drop(sep);
    fai_drop(s);
    list
}

/// Splits `s` on `sep` into a `List String`, *borrowing* both operands (the
/// caller releases them at their last use).
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_split_borrowed(sep: Value, s: Value) -> Value {
    // SAFETY: both are boxed string-like values.
    cons_list(&unsafe { split_pieces(sep, s) })
}

/// Splits `s` on the separator `sep` into an `Array String` (both consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_split(sep: Value, s: Value) -> Value {
    let arr = fai_array_split_borrowed(sep, s);
    fai_drop(sep);
    fai_drop(s);
    arr
}

/// Splits `s` on `sep` into an `Array String`, *borrowing* both operands (the
/// caller releases them at their last use). The contiguous twin of
/// [`fai_string_split_borrowed`]; the pieces follow the same view-or-copy rule.
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_split_borrowed(sep: Value, s: Value) -> Value {
    // SAFETY: both are boxed string-like values.
    array_of_strings(&unsafe { split_pieces(sep, s) })
}

/// Joins a `List String` with the separator `sep` (both consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_join(sep: Value, list: Value) -> Value {
    let result = fai_string_join_borrowed(sep, list);
    fai_drop(sep);
    fai_drop(list);
    result
}

/// Joins a `List String` with `sep`, *borrowing* both operands (the caller
/// releases them at their last use).
#[unsafe(no_mangle)]
pub extern "C" fn fai_string_join_borrowed(sep: Value, list: Value) -> Value {
    // SAFETY: `sep` is a `String`; `list` is a `List String`.
    unsafe {
        let mut cur = list;
        let parts = std::iter::from_fn(move || {
            if !is_boxed(cur) {
                return None;
            }
            let p = as_obj(cur);
            let offset = data_offset(p);
            let head = read_i64(p, offset);
            cur = read_i64(p, offset + 8);
            Some(string_bytes(head))
        });
        join_string_bytes(string_bytes(sep), parts)
    }
}

/// Joins an `Array String` with the separator `sep` (both consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_join(sep: Value, arr: Value) -> Value {
    let result = fai_array_join_borrowed(sep, arr);
    fai_drop(sep);
    fai_drop(arr);
    result
}

/// Joins an `Array String` with `sep`, *borrowing* both operands (the caller
/// releases them at their last use). The contiguous twin of
/// [`fai_string_join_borrowed`].
#[unsafe(no_mangle)]
pub extern "C" fn fai_array_join_borrowed(sep: Value, arr: Value) -> Value {
    // SAFETY: `sep` is a `String`; `arr` is an `Array String`, so only slots
    // `0..length` are live boxed strings.
    unsafe {
        let n = array_len(arr);
        let parts = (0..n).map(|i| string_bytes(read_i64(as_obj(arr), ARRAY_ELEMS_OFFSET + i * 8)));
        join_string_bytes(string_bytes(sep), parts)
    }
}

/// The complete joined length, including separators and allocation-layout limits.
fn joined_string_len(mut lengths: impl Iterator<Item = usize>, separator: usize) -> Option<usize> {
    let first = lengths.next().unwrap_or(0);
    let len = lengths.try_fold(first, |len, part| len.checked_add(separator)?.checked_add(part))?;
    checked_buffer_size(STRING_BYTES_OFFSET, len, 1)?;
    Some(len)
}

/// Copies a replayable sequence of string bytes directly into one final buffer.
///
/// # Safety
/// Cloning `parts` must produce the same immutable byte slices in the same order.
/// The separator and every part must stay live throughout both passes.
unsafe fn join_string_bytes<'a>(
    sep: &[u8],
    parts: impl Iterator<Item = &'a [u8]> + Clone,
) -> Value {
    let len = joined_string_len(parts.clone().map(<[u8]>::len), sep.len())
        .unwrap_or_else(|| fai_allocation_size_panic());
    let result = alloc_string(len, len);
    // SAFETY: the sizing pass validated the full layout, and the replayed parts
    // have identical lengths. The fresh output cannot overlap any input slice.
    unsafe {
        let mut output = result.add(STRING_BYTES_OFFSET);
        let mut first = true;
        for part in parts {
            if !first {
                std::ptr::copy_nonoverlapping(sep.as_ptr(), output, sep.len());
                output = output.add(sep.len());
            }
            first = false;
            std::ptr::copy_nonoverlapping(part.as_ptr(), output, part.len());
            output = output.add(part.len());
        }
        let bytes = std::slice::from_raw_parts(result.add(STRING_BYTES_OFFSET), len);
        if bytes.is_ascii() {
            set_string_ascii(result, true);
        }
    }
    from_obj(result)
}

/// The constructor tags of the built-in `List` (shared with codegen lowering).
const NIL_TAG: i64 = 0;
const CONS_TAG: i64 = 1;

/// Builds a Fai `List` from owned element values (each cons cell owns its head).
fn cons_list(elems: &[Value]) -> Value {
    let mut list = imm_int(NIL_TAG);
    for &e in elems.iter().rev() {
        list = compact_value::<{ CONS_TAG as u32 }, 2>([e, list]);
    }
    list
}

/// Reverses a list prefix in one pass, consuming count and list. Unique cons
/// cells are recycled; shared cells are copied. Every element is preserved.
#[unsafe(no_mangle)]
pub extern "C" fn fai_list_reverse_prefix(count: Value, mut list: Value) -> Value {
    let mut remaining = unbox_int(count);
    fai_drop(count);
    let mut reversed = imm_int(0);
    let mut first = NO_REUSE;
    while remaining > 0 && is_boxed(list) {
        let cell = as_obj(list);
        // SAFETY: a boxed List is a two-uniform-field cons. With sole local
        // ownership its head stays in place and its tail edge transfers to the
        // loop cursor, while the previous reversed prefix transfers into the slot.
        let tail = unsafe {
            let header = header_word(cell);
            let state = header & RC_STATE_MASK;
            let offset =
                if header & COMPACT_DATA != 0 { COMPACT_FIELDS_OFFSET } else { DATA_FIELDS_OFFSET };
            let next = read_i64(cell, offset + 8);
            if state == 1 {
                write_i64(cell, offset + 8, reversed);
                reversed = list;
                next
            } else {
                let head = fai_dup(read_i64(cell, offset));
                let tail = fai_dup(next);
                if state < IMMORTAL_RC {
                    // A shared local cell stays live after this reference is
                    // released. Copy its two edges directly into a compact cons.
                    write_u64(cell, RC_OFFSET, header - 1);
                    let copied = alloc_raw(COMPACT_FIELDS_OFFSET + 16);
                    let metadata = compact_data_metadata(1, 2, 0).expect("compact cons layout");
                    write_u64(copied, RC_OFFSET, metadata | 1);
                    write_i64(copied, COMPACT_FIELDS_OFFSET, head);
                    write_i64(copied, COMPACT_FIELDS_OFFSET + 8, reversed);
                    reversed = from_obj(copied);
                } else {
                    // Atomic and immortal counts retain the general reset path.
                    let token = fai_drop_reuse(list);
                    let fields = [head, reversed];
                    reversed = fai_reuse(token, 1, 2, fields.as_ptr());
                }
                tail
            }
        };
        if first == NO_REUSE {
            first = reversed;
        }
        list = tail;
        remaining -= 1;
    }
    if first == NO_REUSE {
        return list;
    }
    // SAFETY: the first rebuilt cons is retained by the reversed prefix and is
    // unique (shared input cells were copied). Its tail still holds the immediate
    // empty-list placeholder. Transfer the untouched, owned suffix into that slot.
    unsafe {
        let cell = as_obj(first);
        write_i64(cell, data_offset(cell) + 8, list);
    }
    reversed
}

// ---------------------------------------------------------------------------
// Bytes: an immutable contiguous binary byte buffer.
// ---------------------------------------------------------------------------
//
// A `Bytes` value reuses the inline `String` buffer layout — its byte length at
// `STRING_LEN_OFFSET`, its bytes at `STRING_BYTES_OFFSET` — but carries the
// distinct `FAI_BYTES_DESC` (`KIND_BYTES`), so a binary buffer is never confused
// with a UTF-8 `String` (notably in the generic equality/ordering/hash walks).
// `Bytes` has no borrowing-slice form, so it is always a single inline buffer.
// Its elements are bytes exposed to Fai as `Int`s (0–255).

mod byte_class;
mod byte_search;
pub use byte_class::{
    byte_class_table, fai_bytes_span_table, fai_string_bytes_all, fai_string_bytes_all_borrowed,
    fai_string_bytes_all_raw, fai_string_bytes_all_table,
};
pub use byte_search::{
    fai_bytes_find, fai_bytes_find_borrowed, fai_bytes_find_raw, fai_bytes_find_utf8,
    fai_bytes_find_utf8_borrowed, fai_bytes_find_utf8_raw, fai_bytes_span, fai_bytes_span_borrowed,
    fai_bytes_span_raw,
};

/// Allocates a tight `Bytes` object from `bytes` (rc = 1).
fn make_bytes(bytes: &[u8]) -> Value {
    if bytes.is_empty() {
        return EMPTY_BYTES.0.get() as usize as Value;
    }
    let len = bytes.len();
    let size = checked_buffer_size(STRING_BYTES_OFFSET, len, 1)
        .unwrap_or_else(|| fai_allocation_size_panic());
    let p = alloc_obj(size, &FAI_BYTES_DESC);
    // SAFETY: `p` has room for the length field and `len` content bytes.
    unsafe {
        write_u64(p, STRING_LEN_OFFSET, len as u64);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.add(STRING_BYTES_OFFSET), len);
    }
    from_obj(p)
}

/// Borrows a boxed `Bytes` value as a byte slice.
///
/// # Safety
/// `v` is a live boxed `Bytes` value (`KIND_BYTES`).
unsafe fn bytes_bytes<'a>(v: Value) -> &'a [u8] {
    let p = as_obj(v);
    // SAFETY: a `Bytes` cell stores its length inline at `STRING_LEN_OFFSET` and
    // its bytes at `STRING_BYTES_OFFSET`.
    unsafe {
        let len = read_u64(p, STRING_LEN_OFFSET) as usize;
        std::slice::from_raw_parts(p.add(STRING_BYTES_OFFSET), len)
    }
}

/// `Bytes.length`: the byte count (operand consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_length(b: Value) -> Value {
    let length = fai_bytes_length_borrowed(b);
    fai_drop(b);
    length
}

/// `Bytes.length`, borrowing the buffer and returning an owned integer value.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_length_borrowed(b: Value) -> Value {
    // SAFETY: `b` is a boxed `Bytes`; its length is inline at `STRING_LEN_OFFSET`.
    let len = unsafe { read_u64(as_obj(b), STRING_LEN_OFFSET) } as i64;
    fai_box_int(len)
}

/// The common fault for runtime and inlined byte indexing.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_index_panic() {
    fai_panic("Bytes.unsafeGet: index out of bounds");
}

/// `Bytes.unsafeGet`: the byte at index `i` as an `Int` (0–255); aborts on an
/// out-of-bounds index. Both operands consumed.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_get(b: Value, i: Value) -> Value {
    let byte = fai_bytes_get_borrowed(b, i);
    fai_drop(b);
    byte
}

/// `Bytes.unsafeGet`, borrowing the buffer and consuming the index. The returned
/// byte is an immediate integer; an invalid index retains the ordinary fault.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_get_borrowed(b: Value, i: Value) -> Value {
    let idx = unbox_int(i);
    // SAFETY: `b` is a boxed `Bytes`. The byte is copied out before `b` is dropped.
    let byte = unsafe {
        let bytes = bytes_bytes(b);
        if idx < 0 || idx as usize >= bytes.len() {
            fai_bytes_index_panic();
        }
        bytes[idx as usize] as i64
    };
    fai_drop(i);
    fai_box_int(byte)
}

/// `Bytes.concat`: `a` followed by `b` (both consumed). Unique left buffers append
/// in place, growing geometrically with a stop below the mapping boundary when
/// the live data fits there. An atomic buffer with one remaining owner can
/// also append in place. Shared buffers retain value semantics.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_concat(a: Value, b: Value) -> Value {
    // SAFETY: Bytes are inline buffers. A unique left operand cannot alias the
    // right: two owned references would make its count at least two. All copies
    // therefore use disjoint, live ranges within the checked capacity.
    unsafe {
        let (pa, pb) = (as_obj(a), as_obj(b));
        let la = read_u64(pa, STRING_LEN_OFFSET) as usize;
        let lb = read_u64(pb, STRING_LEN_OFFSET) as usize;
        if lb == 0 {
            fai_drop(b);
            return a;
        }
        let unique = match rc_load(pa) {
            1 => true,
            state if state == MT_FLAG | 1 => {
                // A Bytes buffer is a leaf. Acquiring the other owners' release
                // decrements makes their reads complete before mutation. Keep
                // the atomic state: no child graph needs to be republished.
                fence(Ordering::Acquire);
                true
            }
            _ => false,
        };
        let capacity = read_u64(pa, SIZE_OFFSET) as usize - STRING_BYTES_OFFSET;
        if la == 0 && (!unique || capacity == 0) {
            fai_drop(a);
            return b;
        }
        let length = la.checked_add(lb).unwrap_or_else(|| fai_allocation_size_panic());
        let tight_size = checked_buffer_size(STRING_BYTES_OFFSET, length, 1)
            .unwrap_or_else(|| fai_allocation_size_panic());
        if unique && length <= capacity {
            std::ptr::copy_nonoverlapping(
                pb.add(STRING_BYTES_OFFSET),
                pa.add(STRING_BYTES_OFFSET + la),
                lb,
            );
            write_u64(pa, STRING_LEN_OFFSET, length as u64);
            fai_drop(b);
            return a;
        }
        let size = if unique {
            let grown = grow_byte_capacity(capacity, length);
            checked_buffer_size(STRING_BYTES_OFFSET, grown, 1)
                .unwrap_or_else(|| fai_allocation_size_panic())
        } else {
            tight_size
        };
        let output = alloc_obj(size, &FAI_BYTES_DESC);
        write_u64(output, STRING_LEN_OFFSET, length as u64);
        std::ptr::copy_nonoverlapping(
            pa.add(STRING_BYTES_OFFSET),
            output.add(STRING_BYTES_OFFSET),
            la,
        );
        std::ptr::copy_nonoverlapping(
            pb.add(STRING_BYTES_OFFSET),
            output.add(STRING_BYTES_OFFSET + la),
            lb,
        );
        fai_drop(a);
        fai_drop(b);
        from_obj(output)
    }
}

/// Concatenate an owned list of byte buffers. Multiple nonempty chunks copy into
/// one checked allocation; a sole nonempty chunk transfers through the list.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_concat_many(chunks: Value) -> Value {
    let mut cursor = chunks;
    let mut length = 0usize;
    let mut nonempty = 0usize;
    let mut first = None;
    let mut single = None;
    // SAFETY: every boxed list cell has a Bytes head and List tail. The original
    // list stays owned through both walks, keeping every input buffer live.
    unsafe {
        while is_boxed(cursor) {
            let cell = as_obj(cursor);
            let offset = data_offset(cell);
            let head = read_i64(cell, offset);
            first.get_or_insert(head);
            let count = read_u64(as_obj(head), STRING_LEN_OFFSET) as usize;
            length = length.checked_add(count).unwrap_or_else(|| fai_allocation_size_panic());
            if count != 0 {
                nonempty = (nonempty + 1).min(2);
                single = Some(head);
            }
            cursor = read_i64(cell, offset + 8);
        }
        let size = checked_buffer_size(STRING_BYTES_OFFSET, length, 1)
            .unwrap_or_else(|| fai_allocation_size_panic());
        if nonempty <= 1 {
            let result = match single.or(first) {
                Some(value) => fai_dup(value),
                None => make_bytes(&[]),
            };
            fai_drop(chunks);
            return result;
        }
        let output = alloc_obj(size, &FAI_BYTES_DESC);
        write_u64(output, STRING_LEN_OFFSET, length as u64);
        let mut written = 0;
        cursor = chunks;
        while is_boxed(cursor) {
            let cell = as_obj(cursor);
            let offset = data_offset(cell);
            let head = read_i64(cell, offset);
            let bytes = bytes_bytes(head);
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                output.add(STRING_BYTES_OFFSET + written),
                bytes.len(),
            );
            written += bytes.len();
            cursor = read_i64(cell, offset + 8);
        }
        debug_assert_eq!(written, length);
        fai_drop(chunks);
        from_obj(output)
    }
}

/// `Bytes.slice start end b`: the bytes in `[start, end)`, clamped to the buffer.
/// A full-width range transfers the input; other ranges copy. All operands consumed.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_slice(start: Value, end: Value, b: Value) -> Value {
    let s = unbox_int(start);
    let e = unbox_int(end);
    fai_drop(start);
    fai_drop(end);
    fai_bytes_slice_raw(s, e, b)
}

/// Slice owned Bytes at raw signed byte bounds. A full range transfers the input.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_slice_raw(start: i64, end: i64, b: Value) -> Value {
    slice_bytes::<false>(start, end, b)
}

/// Slice a borrowed byte buffer at signed byte offsets. The returned value owns
/// its bytes, including a reference to the original buffer for a full range.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_slice_raw_borrowed(start: i64, end: i64, b: Value) -> Value {
    slice_bytes::<true>(start, end, b)
}

#[inline]
fn slice_bytes<const BORROWED: bool>(start: i64, end: i64, b: Value) -> Value {
    // SAFETY: the typed buffer is live throughout the copy. A full-range
    // result acquires its own reference or takes the incoming owner.
    let result = unsafe {
        let bytes = bytes_bytes(b);
        let len = bytes.len() as i64;
        let lo = start.clamp(0, len) as usize;
        let hi = end.clamp(lo as i64, len) as usize;
        if lo == 0 && hi == bytes.len() {
            return if BORROWED { fai_dup(b) } else { b };
        }
        make_bytes(&bytes[lo..hi])
    };
    if !BORROWED {
        fai_drop(b);
    }
    result
}

/// Decode a borrowed byte range into a pointer-encoded `Option String`.
/// Only the selected range needs to be valid UTF-8.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_text_raw_borrowed(start: i64, end: i64, b: Value) -> Value {
    slice_text::<true>(start, end, b)
}

/// Decode an owned byte range, transferring a unique full-width buffer.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_text_raw(start: i64, end: i64, b: Value) -> Value {
    slice_text::<false>(start, end, b)
}

#[inline]
fn slice_text<const BORROWED: bool>(start: i64, end: i64, b: Value) -> Value {
    // SAFETY: the Bytes owner stays live through validation and copying. Only
    // an exclusively owned, completely validated buffer may change kind. A
    // successful result owns an inline String, so immediate 1 denotes None.
    let result = unsafe {
        let bytes = bytes_bytes(b);
        let length = bytes.len() as i64;
        let lo = start.clamp(0, length);
        let hi = end.clamp(lo, length);
        let range = &bytes[lo as usize..hi as usize];
        let ascii = range.is_ascii();
        if !ascii && std::str::from_utf8(range).is_err() {
            FAI_UNIT
        } else if !BORROWED && range.len() == bytes.len() && rc_load(as_obj(b)) == 1 {
            set_string_ascii(as_obj(b), ascii);
            return b;
        } else {
            make_string_with_ascii(range, ascii)
        }
    };
    if !BORROWED {
        fai_drop(b);
    }
    result
}

/// `Bytes.fromList`: build a buffer from a `List Int` (each element truncated to a
/// byte). The list is consumed.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_from_list(list: Value) -> Value {
    let mut bytes = Vec::new();
    let mut cur = list;
    // A `List` is `[]` (an immediate) or a boxed cons cell `{ head, tail }`.
    while is_boxed(cur) {
        // SAFETY: a boxed `List` value is a cons cell (tag `CONS_TAG`) whose two
        // fields are the head element and the tail; read without consuming (the
        // whole list is dropped once at the end).
        let (head, tail) = unsafe {
            let p = as_obj(cur);
            let offset = data_offset(p);
            (read_i64(p, offset), read_i64(p, offset + 8))
        };
        bytes.push((unbox_int(head) & 0xff) as u8);
        cur = tail;
    }
    let result = make_bytes(&bytes);
    fai_drop(list);
    result
}

/// `Bytes.toList`: a `List Int` with one element (0–255) per byte. The buffer is
/// consumed.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_to_list(b: Value) -> Value {
    // SAFETY: `b` is a boxed `Bytes`; the bytes are read into immediates before
    // `b` is dropped.
    let values: Vec<Value> =
        unsafe { bytes_bytes(b).iter().map(|&byte| imm_int(i64::from(byte))).collect() };
    let list = cons_list(&values);
    fai_drop(b);
    list
}

/// `Bytes.fromString`: transfer a unique inline String buffer, or copy shared
/// strings and substring views. The string is consumed.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_from_string(s: Value) -> Value {
    // SAFETY: a unique inline String owns its complete buffer. Bytes has the same
    // header/length/payload layout; changing its descriptor cannot affect an alias.
    // Shared strings and views retain their descriptor and are copied instead.
    let result = unsafe {
        let p = as_obj(s);
        if !is_string_slice(s) && rc_load(p) == 1 {
            write_ptr(p, DESC_OFFSET, (&raw const FAI_BYTES_DESC).cast());
            return s;
        }
        make_bytes(string_bytes(s))
    };
    fai_drop(s);
    result
}

/// `Bytes.toString` (unsafe): transfer a unique buffer or copy shared bytes.
/// The caller guarantees the bytes are valid UTF-8 (the `Bytes` module guards this
/// with [`fai_bytes_is_utf8`]). The buffer is consumed.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_to_string(b: Value) -> Value {
    // SAFETY: the caller established UTF-8 validity. A unique Bytes buffer shares
    // the inline String layout and has no aliases; its new descriptor records the
    // actual ASCII property. Shared buffers remain unchanged and are copied.
    let result = unsafe {
        let p = as_obj(b);
        if rc_load(p) == 1 {
            set_string_ascii(p, bytes_bytes(b).is_ascii());
            return b;
        }
        make_string(bytes_bytes(b))
    };
    fai_drop(b);
    result
}

/// `Bytes.isValidUtf8`: whether the buffer's bytes are valid UTF-8 (operand
/// consumed).
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_is_utf8(b: Value) -> Value {
    let valid = fai_bytes_is_utf8_borrowed(b);
    fai_drop(b);
    valid
}

/// `Bytes.isValidUtf8`, borrowing the immutable buffer for the complete scan.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_is_utf8_borrowed(b: Value) -> Value {
    // SAFETY: `b` is a boxed `Bytes`.
    let valid = unsafe { std::str::from_utf8(bytes_bytes(b)).is_ok() };
    from_bool(valid)
}

/// Appends `src` to `buf`, reusing a uniquely owned buffer's spare capacity.
/// An empty `src` leaves `buf` untouched, retaining any reservation. A shared
/// or full buffer copies into a fresh allocation, leaving aliases immutable.
fn append_bytes(buf: Value, src: &[u8]) -> Value {
    if src.is_empty() {
        return buf;
    }
    // SAFETY: Bytes are inline buffers. A unique buffer cannot alias `src`:
    // strings and bytes have distinct kinds, and stack windows are local.
    unsafe {
        let p = as_obj(buf);
        let la = read_u64(p, STRING_LEN_OFFSET) as usize;
        let length = la.checked_add(src.len()).unwrap_or_else(|| fai_allocation_size_panic());
        let unique = match rc_load(p) {
            1 => true,
            state if state == MT_FLAG | 1 => {
                // A Bytes buffer is a leaf. Acquiring the other owners' release
                // decrements makes their reads complete before mutation.
                fence(Ordering::Acquire);
                true
            }
            _ => false,
        };
        let capacity = read_u64(p, SIZE_OFFSET) as usize - STRING_BYTES_OFFSET;
        if unique && length <= capacity {
            std::ptr::copy_nonoverlapping(src.as_ptr(), p.add(STRING_BYTES_OFFSET + la), src.len());
            write_u64(p, STRING_LEN_OFFSET, length as u64);
            return buf;
        }
        let cap = if unique { grow_byte_capacity(capacity, length) } else { length };
        let size = checked_buffer_size(STRING_BYTES_OFFSET, cap, 1)
            .unwrap_or_else(|| fai_allocation_size_panic());
        let output = alloc_obj(size, &FAI_BYTES_DESC);
        write_u64(output, STRING_LEN_OFFSET, length as u64);
        std::ptr::copy_nonoverlapping(
            p.add(STRING_BYTES_OFFSET),
            output.add(STRING_BYTES_OFFSET),
            la,
        );
        std::ptr::copy_nonoverlapping(
            src.as_ptr(),
            output.add(STRING_BYTES_OFFSET + la),
            src.len(),
        );
        fai_drop(buf);
        from_obj(output)
    }
}

/// `Bytes.withCapacity`: uniform-ABI entry (consumes boxed/immediate `cap`).
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_with_capacity(cap: Value) -> Value {
    let count = unbox_int(cap);
    fai_drop(cap);
    fai_bytes_with_capacity_raw(count)
}

/// `Bytes.withCapacity`: an empty buffer reserving `cap` bytes for its first
/// appends. A nonpositive capacity returns the shared empty buffer.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_with_capacity_raw(cap: i64) -> Value {
    if cap <= 0 {
        return make_bytes(&[]);
    }
    let cap = usize::try_from(cap).unwrap_or_else(|_| fai_allocation_size_panic());
    let size = checked_buffer_size(STRING_BYTES_OFFSET, cap, 1)
        .unwrap_or_else(|| fai_allocation_size_panic());
    let p = alloc_obj(size, &FAI_BYTES_DESC);
    // SAFETY: the fresh buffer has room for the length field and `cap` bytes.
    unsafe { write_u64(p, STRING_LEN_OFFSET, 0) };
    from_obj(p)
}

fn push_boxed_int(b: Value, v: Value, f: extern "C" fn(Value, i64) -> Value) -> Value {
    let n = unbox_int(v);
    fai_drop(v);
    f(b, n)
}

fn push_boxed_float(b: Value, v: Value, f: extern "C" fn(Value, f64) -> Value) -> Value {
    let x = unbox_float(v);
    fai_drop(v);
    f(b, x)
}

fn read_boxed_int(b: Value, offset: Value, f: extern "C" fn(Value, i64) -> i64) -> Value {
    let off = unbox_int(offset);
    fai_drop(offset);
    fai_box_int(f(b, off))
}

fn read_boxed_float(b: Value, offset: Value, f: extern "C" fn(Value, i64) -> f64) -> Value {
    let off = unbox_int(offset);
    fai_drop(offset);
    fai_box_float(f(b, off).to_bits() as i64)
}

/// `Bytes.pushByte`: uniform-ABI entry.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_byte(b: Value, v: Value) -> Value {
    push_boxed_int(b, v, fai_bytes_push_byte_raw)
}

/// `Bytes.pushU16Le`: uniform-ABI entry.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_u16_le(b: Value, v: Value) -> Value {
    push_boxed_int(b, v, fai_bytes_push_u16_le_raw)
}

/// `Bytes.pushU16Be`: uniform-ABI entry.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_u16_be(b: Value, v: Value) -> Value {
    push_boxed_int(b, v, fai_bytes_push_u16_be_raw)
}

/// `Bytes.pushU32Le`: uniform-ABI entry.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_u32_le(b: Value, v: Value) -> Value {
    push_boxed_int(b, v, fai_bytes_push_u32_le_raw)
}

/// `Bytes.pushU32Be`: uniform-ABI entry.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_u32_be(b: Value, v: Value) -> Value {
    push_boxed_int(b, v, fai_bytes_push_u32_be_raw)
}

/// `Bytes.pushI64Le`: uniform-ABI entry.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_i64_le(b: Value, v: Value) -> Value {
    push_boxed_int(b, v, fai_bytes_push_i64_le_raw)
}

/// `Bytes.pushI64Be`: uniform-ABI entry.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_i64_be(b: Value, v: Value) -> Value {
    push_boxed_int(b, v, fai_bytes_push_i64_be_raw)
}

/// `Bytes.pushF32Le`: uniform-ABI entry.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_f32_le(b: Value, v: Value) -> Value {
    push_boxed_float(b, v, fai_bytes_push_f32_le_raw)
}

/// `Bytes.pushF32Be`: uniform-ABI entry.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_f32_be(b: Value, v: Value) -> Value {
    push_boxed_float(b, v, fai_bytes_push_f32_be_raw)
}

/// `Bytes.pushF64Le`: uniform-ABI entry.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_f64_le(b: Value, v: Value) -> Value {
    push_boxed_float(b, v, fai_bytes_push_f64_le_raw)
}

/// `Bytes.pushF64Be`: uniform-ABI entry.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_f64_be(b: Value, v: Value) -> Value {
    push_boxed_float(b, v, fai_bytes_push_f64_be_raw)
}

/// `Bytes.unsafeGetU16Le`: uniform-ABI entry borrowing `b`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_u16_le_borrowed(b: Value, offset: Value) -> Value {
    read_boxed_int(b, offset, fai_bytes_read_u16_le_raw_borrowed)
}

/// `Bytes.unsafeGetU16Be`: uniform-ABI entry borrowing `b`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_u16_be_borrowed(b: Value, offset: Value) -> Value {
    read_boxed_int(b, offset, fai_bytes_read_u16_be_raw_borrowed)
}

/// `Bytes.unsafeGetU32Le`: uniform-ABI entry borrowing `b`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_u32_le_borrowed(b: Value, offset: Value) -> Value {
    read_boxed_int(b, offset, fai_bytes_read_u32_le_raw_borrowed)
}

/// `Bytes.unsafeGetU32Be`: uniform-ABI entry borrowing `b`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_u32_be_borrowed(b: Value, offset: Value) -> Value {
    read_boxed_int(b, offset, fai_bytes_read_u32_be_raw_borrowed)
}

/// `Bytes.unsafeGetI64Le`: uniform-ABI entry borrowing `b`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_i64_le_borrowed(b: Value, offset: Value) -> Value {
    read_boxed_int(b, offset, fai_bytes_read_i64_le_raw_borrowed)
}

/// `Bytes.unsafeGetI64Be`: uniform-ABI entry borrowing `b`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_i64_be_borrowed(b: Value, offset: Value) -> Value {
    read_boxed_int(b, offset, fai_bytes_read_i64_be_raw_borrowed)
}

/// `Bytes.unsafeGetF32Le`: uniform-ABI entry borrowing `b`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_f32_le_borrowed(b: Value, offset: Value) -> Value {
    read_boxed_float(b, offset, fai_bytes_read_f32_le_raw_borrowed)
}

/// `Bytes.unsafeGetF32Be`: uniform-ABI entry borrowing `b`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_f32_be_borrowed(b: Value, offset: Value) -> Value {
    read_boxed_float(b, offset, fai_bytes_read_f32_be_raw_borrowed)
}

/// `Bytes.unsafeGetF64Le`: uniform-ABI entry borrowing `b`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_f64_le_borrowed(b: Value, offset: Value) -> Value {
    read_boxed_float(b, offset, fai_bytes_read_f64_le_raw_borrowed)
}

/// `Bytes.unsafeGetF64Be`: uniform-ABI entry borrowing `b`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_f64_be_borrowed(b: Value, offset: Value) -> Value {
    read_boxed_float(b, offset, fai_bytes_read_f64_be_raw_borrowed)
}

/// `Bytes.pushByte`: append the low eight bits of `v`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_byte_raw(b: Value, v: i64) -> Value {
    append_bytes(b, &[(v & 0xff) as u8])
}

/// `Bytes.pushU16Le`: append the low sixteen bits of `v`, little-endian.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_u16_le_raw(b: Value, v: i64) -> Value {
    let bytes = (v as u16).to_le_bytes();
    append_bytes(b, &bytes)
}

/// `Bytes.pushU16Be`: append the low sixteen bits of `v`, big-endian.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_u16_be_raw(b: Value, v: i64) -> Value {
    let bytes = (v as u16).to_be_bytes();
    append_bytes(b, &bytes)
}

/// `Bytes.pushU32Le`: append the low thirty-two bits of `v`, little-endian.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_u32_le_raw(b: Value, v: i64) -> Value {
    let bytes = (v as u32).to_le_bytes();
    append_bytes(b, &bytes)
}

/// `Bytes.pushU32Be`: append the low thirty-two bits of `v`, big-endian.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_u32_be_raw(b: Value, v: i64) -> Value {
    let bytes = (v as u32).to_be_bytes();
    append_bytes(b, &bytes)
}

/// `Bytes.pushI64Le`: append all sixty-four bits of `v`, little-endian.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_i64_le_raw(b: Value, v: i64) -> Value {
    let bytes = v.to_le_bytes();
    append_bytes(b, &bytes)
}

/// `Bytes.pushI64Be`: append all sixty-four bits of `v`, big-endian.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_i64_be_raw(b: Value, v: i64) -> Value {
    let bytes = v.to_be_bytes();
    append_bytes(b, &bytes)
}

/// `Bytes.pushF32Le`: append `v` as IEEE-754 binary32, little-endian.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_f32_le_raw(b: Value, v: f64) -> Value {
    let bytes = (v as f32).to_le_bytes();
    append_bytes(b, &bytes)
}

/// `Bytes.pushF32Be`: append `v` as IEEE-754 binary32, big-endian.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_f32_be_raw(b: Value, v: f64) -> Value {
    let bytes = (v as f32).to_be_bytes();
    append_bytes(b, &bytes)
}

/// `Bytes.pushF64Le`: append every bit of `v` as binary64, little-endian.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_f64_le_raw(b: Value, v: f64) -> Value {
    let bytes = v.to_bits().to_le_bytes();
    append_bytes(b, &bytes)
}

/// `Bytes.pushF64Be`: append every bit of `v` as binary64, big-endian.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_f64_be_raw(b: Value, v: f64) -> Value {
    let bytes = v.to_bits().to_be_bytes();
    append_bytes(b, &bytes)
}

/// `Bytes.pushString`: append the raw UTF-8 bytes of a borrowed `String`,
/// including a borrowing substring view. There is no prefix or terminator.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_push_string_borrowed(b: Value, s: Value) -> Value {
    // SAFETY: `s` is a live String (inline or view), borrowed for this call.
    // A live String buffer and a live Bytes buffer never alias.
    let src = unsafe { string_bytes(s) };
    append_bytes(b, src)
}

/// Copies `N` bytes at `offset` out of a borrowed buffer, aborting on a
/// negative or truncated window. The copy is valid at any byte alignment.
///
/// # Safety
/// `b` is a live boxed `Bytes` value.
unsafe fn read_bytes_window<const N: usize>(b: Value, offset: i64) -> [u8; N] {
    // SAFETY: `b` is a boxed Bytes; every byte read is checked to lie inside
    // its initialized prefix.
    unsafe {
        let bytes = bytes_bytes(b);
        if offset < 0 || bytes.len() < N || (offset as usize) > bytes.len() - N {
            fai_bytes_index_panic();
        }
        let mut window = [0u8; N];
        std::ptr::copy_nonoverlapping(bytes.as_ptr().add(offset as usize), window.as_mut_ptr(), N);
        window
    }
}

/// `Bytes.unsafeGetU16Le`, reading at any byte offset.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_u16_le_raw_borrowed(b: Value, offset: i64) -> i64 {
    // SAFETY: `b` is a borrowed live Bytes buffer.
    let bytes = unsafe { read_bytes_window::<2>(b, offset) };
    i64::from(u16::from_le_bytes(bytes))
}

/// `Bytes.unsafeGetU16Be`, reading at any byte offset.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_u16_be_raw_borrowed(b: Value, offset: i64) -> i64 {
    // SAFETY: `b` is a borrowed live Bytes buffer.
    let bytes = unsafe { read_bytes_window::<2>(b, offset) };
    i64::from(u16::from_be_bytes(bytes))
}

/// `Bytes.unsafeGetU32Le`, reading at any byte offset.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_u32_le_raw_borrowed(b: Value, offset: i64) -> i64 {
    // SAFETY: `b` is a borrowed live Bytes buffer.
    let bytes = unsafe { read_bytes_window::<4>(b, offset) };
    i64::from(u32::from_le_bytes(bytes))
}

/// `Bytes.unsafeGetU32Be`, reading at any byte offset.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_u32_be_raw_borrowed(b: Value, offset: i64) -> i64 {
    // SAFETY: `b` is a borrowed live Bytes buffer.
    let bytes = unsafe { read_bytes_window::<4>(b, offset) };
    i64::from(u32::from_be_bytes(bytes))
}

/// `Bytes.unsafeGetI64Le`, reading at any byte offset.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_i64_le_raw_borrowed(b: Value, offset: i64) -> i64 {
    // SAFETY: `b` is a borrowed live Bytes buffer.
    let bytes = unsafe { read_bytes_window::<8>(b, offset) };
    i64::from_le_bytes(bytes)
}

/// `Bytes.unsafeGetI64Be`, reading at any byte offset.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_i64_be_raw_borrowed(b: Value, offset: i64) -> i64 {
    // SAFETY: `b` is a borrowed live Bytes buffer.
    let bytes = unsafe { read_bytes_window::<8>(b, offset) };
    i64::from_be_bytes(bytes)
}

/// `Bytes.unsafeGetF32Le`, reading IEEE-754 binary32 and widening exactly.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_f32_le_raw_borrowed(b: Value, offset: i64) -> f64 {
    // SAFETY: `b` is a borrowed live Bytes buffer.
    let bytes = unsafe { read_bytes_window::<4>(b, offset) };
    f64::from(f32::from_le_bytes(bytes))
}

/// `Bytes.unsafeGetF32Be`, reading IEEE-754 binary32 and widening exactly.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_f32_be_raw_borrowed(b: Value, offset: i64) -> f64 {
    // SAFETY: `b` is a borrowed live Bytes buffer.
    let bytes = unsafe { read_bytes_window::<4>(b, offset) };
    f64::from(f32::from_be_bytes(bytes))
}

/// `Bytes.unsafeGetF64Le`, reading every bit of an IEEE-754 binary64 value.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_f64_le_raw_borrowed(b: Value, offset: i64) -> f64 {
    // SAFETY: `b` is a borrowed live Bytes buffer.
    let bytes = unsafe { read_bytes_window::<8>(b, offset) };
    f64::from_bits(u64::from_le_bytes(bytes))
}

/// `Bytes.unsafeGetF64Be`, reading every bit of an IEEE-754 binary64 value.
#[unsafe(no_mangle)]
pub extern "C" fn fai_bytes_read_f64_be_raw_borrowed(b: Value, offset: i64) -> f64 {
    // SAFETY: `b` is a borrowed live Bytes buffer.
    let bytes = unsafe { read_bytes_window::<8>(b, offset) };
    f64::from_bits(u64::from_be_bytes(bytes))
}

// ---------------------------------------------------------------------------
// Closures & application.
// ---------------------------------------------------------------------------

/// The ABI of every compiled Fai function: it borrows its closure's environment
/// and consumes its `args` (an array of exactly `arity` owned values).
type CodeFn = unsafe extern "C" fn(env: *const i64, args: *const i64) -> Value;

/// An immortal, capture-free intrinsic function using the ordinary closure ABI.
#[repr(C)]
pub struct IntrinsicClosure {
    rc: std::sync::atomic::AtomicU64,
    descriptor: &'static Descriptor,
    size: u64,
    code: CodeFn,
    arity: u64,
    captures: u64,
}

const _: () = assert!(std::mem::size_of::<IntrinsicClosure>() == CLOSURE_ENV_OFFSET);
const _: () = assert!(std::mem::offset_of!(IntrinsicClosure, code) == CLOSURE_CODE_OFFSET);

unsafe extern "C" fn int_sub_closure(_env: *const i64, args: *const i64) -> Value {
    // SAFETY: exact application of this two-argument closure supplies two owned
    // uniform Int values. The primitive consumes both, including boxed inputs.
    unsafe { fai_int_sub(*args, *args.add(1)) }
}

/// Canonical first-class Int subtraction, with no captures or allocation.
#[unsafe(no_mangle)]
pub static FAI_INT_SUB_CLOSURE: IntrinsicClosure = IntrinsicClosure {
    rc: std::sync::atomic::AtomicU64::new(IMMORTAL_RC),
    descriptor: &FAI_CLOSURE_DESC,
    size: CLOSURE_ENV_OFFSET as u64,
    code: int_sub_closure,
    arity: 2,
    captures: 0,
};

/// Allocates a closure capturing `env_count` slots (rc = 1).
///
/// # Safety
/// `env` must point to `env_count` owned values, whose ownership transfers into
/// the closure. `code` must implement the uniform closure ABI for the given `arity`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_make_closure(
    code: *const u8,
    arity: u64,
    env_count: u64,
    env: *const i64,
) -> Value {
    let size = CLOSURE_ENV_OFFSET + env_count as usize * 8;
    let p = alloc_obj(size, &FAI_CLOSURE_DESC);
    note_closure_alloc();
    // SAFETY: `p` has room for the closure fields and `env_count` slots; `env`
    // points to `env_count` values.
    unsafe {
        write_ptr(p, CLOSURE_CODE_OFFSET, code);
        write_u64(p, CLOSURE_ARITY_OFFSET, arity);
        write_u64(p, CLOSURE_ENV_COUNT_OFFSET, env_count);
        for i in 0..env_count as usize {
            write_i64(p, CLOSURE_ENV_OFFSET + i * 8, *env.add(i));
        }
    }
    from_obj(p)
}

/// Allocates a partial application capturing `func` and `nargs` arguments
/// (rc = 1). Ownership of `func` and the args transfers in. The target is
/// always a closure: extending a partial application combines its arguments
/// before checking the original target's arity.
unsafe fn make_pap(func: Value, args: *const i64, nargs: u64) -> Value {
    let size = PAP_ARGS_OFFSET + nargs as usize * 8;
    let p = alloc_obj(size, &FAI_PAP_DESC);
    note_pap_alloc();
    // SAFETY: `p` has room for the fields and `nargs` slots; `args` points to
    // `nargs` values.
    unsafe {
        write_i64(p, PAP_FUNC_OFFSET, func);
        write_u64(p, PAP_NARGS_OFFSET, nargs);
        for i in 0..nargs as usize {
            write_i64(p, PAP_ARGS_OFFSET + i * 8, *args.add(i));
        }
    }
    from_obj(p)
}

/// Expand a partial application in a separate frame. Most calls need just a
/// few slots; a wider application still uses one contiguous argument array.
///
/// # Safety
/// `callee` is a heap or stack partial application. Its owner transfers
/// unless `BORROWED`, in which case it must survive the entire call.
/// `args` supplies `argc` owned values and may be null only for zero arguments.
#[inline(never)]
unsafe fn apply_pap<const BORROWED: bool>(callee: Value, argc: usize, args: *const Value) -> Value {
    let p = as_obj(callee);
    // SAFETY: both kinds of partial application have the same layout. The
    // saved arguments always need independent owners. A borrowed shell keeps
    // its target alive; a consumed shell must release before the call so the
    // last prefix can become unique again.
    unsafe {
        let stored = read_u64(p, PAP_NARGS_OFFSET) as usize;
        let total = stored + argc;
        let mut local = [MaybeUninit::uninit(); 4];
        let mut wide;
        let combined = if total <= local.len() {
            &mut local[..total]
        } else {
            wide = Vec::<Value>::with_capacity(total);
            &mut wide.spare_capacity_mut()[..total]
        };
        let func = read_i64(p, PAP_FUNC_OFFSET);
        let (prefix, suffix) = combined.split_at_mut(stored);
        for (i, slot) in prefix.iter_mut().enumerate() {
            slot.write(fai_dup(read_i64(p, PAP_ARGS_OFFSET + i * 8)));
        }
        for (i, slot) in suffix.iter_mut().enumerate() {
            slot.write(*args.add(i));
        }
        if !BORROWED {
            fai_dup(func);
            fai_drop(callee);
        }
        debug_assert!(is_boxed(func));
        debug_assert!(matches!(object_kind(as_obj(func)), KIND_CLOSURE | KIND_STACK_CLOSURE));
        // Both slices were filled, and ownership transfers to the call. The
        // storage stays live through suspension and any over-application.
        // Heap partials retain the original closure; stack partials store a
        // static function closure. Neither can contain a nested partial target.
        apply_closure(func, total as u64, combined.assume_init_ref().as_ptr(), BORROWED)
    }
}

/// Apply one owned argument passed in a register. The uniform closure still
/// expects a slot array, and can borrow the argument's address for this call.
///
/// # Safety
/// The caller transfers a function value and its argument. The argument must
/// match the first parameter of the closure or remaining partial application.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_apply_one(callee: Value, argument: Value) -> Value {
    // SAFETY: the function and the one slot transfer to this call.
    unsafe { apply_args::<false>(callee, 1, &argument) }
}

/// Apply one owned argument while borrowing the function.
///
/// # Safety
/// The caller must keep the function alive through return, including any
/// suspension. The argument must match its next parameter and transfers in.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_apply_one_borrowed(callee: Value, argument: Value) -> Value {
    // SAFETY: the caller owns the function throughout; the slot is owned.
    unsafe { apply_args::<true>(callee, 1, &argument) }
}

/// Applies `callee` to `argc` arguments, handling exact, partial, and
/// over-application. Consumes `callee` and every argument.
///
/// # Safety
/// `callee` must be a closure or partial-application value; `args` must point to
/// `argc` owned values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_apply_n(callee: Value, argc: u64, args: *const i64) -> Value {
    // SAFETY: the caller transfers the function and the entire prefix.
    unsafe { apply_args::<false>(callee, argc, args) }
}

/// Apply owned arguments while borrowing the function. An escaping partial
/// application acquires its own reference to the target.
///
/// # Safety
/// The caller keeps the closure or partial application alive through return,
/// including any suspension. `args` supplies `argc` owned values as in
/// [`fai_apply_n`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_apply_n_borrowed(callee: Value, argc: u64, args: *const i64) -> Value {
    // SAFETY: the caller retains the function and transfers the prefix.
    unsafe { apply_args::<true>(callee, argc, args) }
}

// Specialize the register and vector entries with the same dispatch and
// ownership rules. Only the callee may be borrowed.
#[inline(always)]
unsafe fn apply_args<const BORROWED: bool>(callee: Value, argc: u64, args: *const Value) -> Value {
    if !is_boxed(callee) {
        fai_panic("application of a non-function value");
    }
    let p = as_obj(callee);
    // SAFETY: the callee is live. Check the header before reading its
    // descriptor, then dispatch only to the matching layout.
    unsafe {
        let header = header_word(p);
        if header & COMPACT_DATA == 0 {
            match desc_kind(obj_descriptor(p)) {
                KIND_CLOSURE | KIND_STACK_CLOSURE => {
                    return apply_closure(callee, argc, args, BORROWED || header == IMMORTAL_RC);
                }
                KIND_PAP | KIND_STACK_PAP => {
                    return apply_pap::<BORROWED>(callee, argc as usize, args);
                }
                _ => {}
            }
        }
    }
    fai_panic("application of a non-function value (bad descriptor)")
}

/// Apply a known closure to an owned argument prefix. Over-application still
/// dispatches the returned value, which can itself be a partial application.
///
/// # Safety
/// `callee` is a closure, retained through return if `borrowed` and
/// transferred otherwise. `args` supplies `argc` owned values.
#[inline(always)]
unsafe fn apply_closure(callee: Value, argc: u64, args: *const Value, borrowed: bool) -> Value {
    let p = as_obj(callee);
    // SAFETY: both closure kinds have the same arity slot.
    let arity = unsafe { read_u64(p, CLOSURE_ARITY_OFFSET) };
    if argc < arity {
        let target = if borrowed { fai_dup(callee) } else { callee };
        // SAFETY: `args` holds `argc` owned values; ownership moves into the PAP.
        return unsafe { make_pap(target, args, argc) };
    }
    // SAFETY: the uniform entry consumes exactly the first `arity` slots.
    // Its environment remains live through the call, even if it parks.
    let result = unsafe {
        let code = read_ptr(p, CLOSURE_CODE_OFFSET);
        let entry: CodeFn = std::mem::transmute::<*const u8, CodeFn>(code);
        entry(p.add(CLOSURE_ENV_OFFSET).cast(), args)
    };
    if !borrowed {
        fai_drop(callee);
    }
    if argc == arity {
        result
    } else {
        // SAFETY: `args.add(arity)` points to the remaining `argc - arity` args.
        unsafe { fai_apply_n(result, argc - arity, args.add(arity as usize)) }
    }
}

// ---------------------------------------------------------------------------
// Structural equality.
// ---------------------------------------------------------------------------

/// Structural equality over non-function values, returning a `Bool` (operands
/// consumed). Function equality is rejected by the type checker, so closures are
/// never compared here.
#[unsafe(no_mangle)]
pub extern "C" fn fai_equal(a: Value, b: Value) -> Value {
    let r = values_equal(a, b);
    fai_drop(a);
    fai_drop(b);
    from_bool(r)
}

/// Structural equality that *borrows* its operands (the caller retains ownership
/// and releases them at their last use). Used for boxed operands that reference
/// counting lent rather than transferred.
#[unsafe(no_mangle)]
pub extern "C" fn fai_equal_borrowed(a: Value, b: Value) -> Value {
    from_bool(values_equal(a, b))
}

#[inline]
fn function_kind(kind: u64) -> bool {
    matches!(kind, KIND_CLOSURE | KIND_STACK_CLOSURE | KIND_PAP | KIND_STACK_PAP)
}

/// A polymorphic comparison can encounter a function even when the operand's
/// static type is unknown. Keep the checked kind for structural dispatch:
/// a changing shared count does not change the object's representation.
#[inline]
fn comparable_kind(value: Value) -> Option<u64> {
    if !is_boxed(value) {
        return None;
    }
    // SAFETY: the comparison borrows this boxed operand throughout the walk.
    let kind = unsafe { object_kind(as_obj(value)) };
    if function_kind(kind) {
        terminal::restore_on_fault();
        process::restore_on_fault();
        eprintln!("fai: equality/ordering is not defined on functions");
        std::process::exit(71);
    }
    Some(kind)
}

/// Native resource handles compare by the identity of their retained resource,
/// not by the allocation address of a particular Fai wrapper.
fn is_resource_kind(kind: u64) -> bool {
    matches!(
        kind,
        KIND_TASK
            | KIND_CHANNEL
            | KIND_NURSERY
            | KIND_NET
            | KIND_FILE
            | KIND_TLS
            | KIND_SQLITE
            | KIND_TERMINAL
            | KIND_PROCESS
    )
}

fn resource_identity(v: Value) -> u64 {
    // SAFETY: callers have checked the resource descriptor; each resource cell
    // owns an Arc pointer in the common handle slot.
    unsafe { read_u64(as_obj(v), HANDLE_PTR_OFFSET) }
}

/// The common coordinate/record-key shape, with no boxed or raw scalar fields.
#[inline]
fn immediate_pair(value: Value) -> Option<[Value; 2]> {
    if !is_boxed(value) {
        return None;
    }
    // SAFETY: a boxed value has a live header. The exact metadata check proves
    // that both following slots exist and contain uniform values.
    unsafe {
        let p = as_obj(value);
        let header = header_word(p);
        let expected = compact_data_metadata(0, 2, 0).expect("compact pair shape");
        if header & !RC_STATE_MASK != expected {
            return None;
        }
        let first = read_i64(p, COMPACT_FIELDS_OFFSET);
        let second = read_i64(p, COMPACT_FIELDS_OFFSET + 8);
        ((first & second & 1) != 0).then_some([first, second])
    }
}

fn values_equal(a: Value, b: Value) -> bool {
    if let Some(left) = immediate_pair(a)
        && let Some(right) = immediate_pair(b)
    {
        return left[0] == right[0] && left[1] == right[1];
    }
    structural::compare::<false>(a, b).is_eq()
}

/// The logical bits of a Float field. If one operand's descriptor marks a Float,
/// the matching field in the same-typed other operand is raw or a boxed Float.
fn float_slot_bits(field: Value, scalar: bool) -> u64 {
    if scalar { field as u64 } else { unbox_float(field).to_bits() }
}

/// Structural ordering of two values, returning `-1`/`0`/`1` as an immediate
/// `Int` (operands consumed). Undefined on functions (rejected by the type
/// checker). Backs `< <= > >=` on non-numeric types.
#[unsafe(no_mangle)]
pub extern "C" fn fai_compare(a: Value, b: Value) -> Value {
    let ord = values_compare(a, b);
    fai_drop(a);
    fai_drop(b);
    imm_int(match ord {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    })
}

/// Structural ordering that *borrows* its operands (see [`fai_equal_borrowed`]).
#[unsafe(no_mangle)]
pub extern "C" fn fai_compare_borrowed(a: Value, b: Value) -> Value {
    imm_int(match values_compare(a, b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    })
}

fn values_compare(a: Value, b: Value) -> std::cmp::Ordering {
    if let Some(left) = immediate_pair(a)
        && let Some(right) = immediate_pair(b)
    {
        return left.cmp(&right);
    }
    structural::compare::<true>(a, b)
}

/// Reads a data value's tag as an immediate `Int`, without consuming it.
fn data_tag(v: Value) -> Value {
    if is_boxed(v) {
        // SAFETY: a boxed data value has a tag in its compact or extended header.
        imm_int(unsafe { object_data_tag(as_obj(v)) as i64 })
    } else {
        v
    }
}

// ---------------------------------------------------------------------------
// Structural hashing.
// ---------------------------------------------------------------------------

/// A 64-bit avalanche finalizer (the splitmix64 mix step, the same constants the
/// standard library's pseudo-random source uses). It spreads structured or
/// sequential inputs across the whole word, so masking the low bits for a bucket
/// index distributes well.
fn mix64(z: u64) -> u64 {
    let z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Folds a child hash into the accumulator order-sensitively (a rotation keeps a
/// field's position significant, matching the field-by-field structural
/// equality). The completed aggregate is avalanched once after all its fields.
fn hash_combine(acc: u64, child: u64) -> u64 {
    (acc.rotate_left(5) ^ child).wrapping_mul(0x517c_c1b7_2722_0a95)
}

/// FNV-1a over the bytes, then avalanched, so two strings of equal content hash
/// the same whether each is an inline buffer or a borrowing slice view.
fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325; // FNV-1a 64-bit offset basis.
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3); // FNV-1a 64-bit prime.
    }
    mix64(h)
}

#[inline]
fn hash_immediate_pair([first, second]: [Value; 2]) -> u64 {
    let seed = mix64(2u64.rotate_left(32));
    let first = (first >> 1) as u64;
    let second = (second >> 1) as u64;
    mix64(hash_combine(hash_combine(seed, first), second))
}

/// A structural hash of `v`, mirroring [`values_equal`] exactly so that equal
/// values hash equally (`a = b` ⇒ `hash a = hash b`). Undefined on functions
/// (rejected by the type checker; this guards the residual polymorphic case).
fn values_hash(v: Value) -> u64 {
    if let Some(pair) = immediate_pair(v) {
        return hash_immediate_pair(pair);
    }
    if !is_boxed(v) {
        // An immediate: an `Int` that fits the 63-bit payload, a `Bool`, a `Char`,
        // or a nullary constructor (whose payload is its tag). A value small enough
        // to be immediate is never also boxed, so hashing the decoded payload
        // agrees with a boxed `Int` of the same logical value (hashed via
        // `unbox_int` below).
        return mix64((v >> 1) as u64);
    }
    // SAFETY: `v` is boxed, so it has a valid descriptor.
    let kind = unsafe { object_kind(as_obj(v)) };
    match kind {
        KIND_DATA | KIND_ARRAY => structural::hash(v, kind),
        _ => hash_leaf(v, kind),
    }
}

fn hash_leaf(v: Value, kind: u64) -> u64 {
    if function_kind(kind) {
        terminal::restore_on_fault();
        process::restore_on_fault();
        eprintln!("fai: hashing is not defined on functions");
        std::process::exit(71);
    }
    if is_string_kind(kind) {
        // SAFETY: `v` is a boxed string-like value (inline buffer or slice view).
        return hash_bytes(unsafe { string_bytes(v) });
    }
    if kind == KIND_BYTES {
        // SAFETY: `v` is a boxed `Bytes` buffer; hash its content (agreeing with
        // `Bytes` equality).
        return hash_bytes(unsafe { bytes_bytes(v) });
    }
    match kind {
        // A boxed (overflowed) `Int`: hash the logical 64-bit value.
        KIND_INT => mix64(unbox_int(v) as u64),
        // A boxed `Float` compares by its raw bits, so hash the same bits.
        // SAFETY: `v` is a boxed float.
        KIND_FLOAT => mix64(unsafe { read_u64(as_obj(v), FLOAT_VALUE_OFFSET) }),
        // The niche `None` sentinel must hash identically to a standard `None`
        // (the immediate nullary tag-0, which hits the immediate path above as
        // `mix64(0)`), since the two compare equal.
        KIND_NONE => mix64(0),
        KIND_REGEX => regex_engine::hash(v),
        KIND_COMPRESSION => compression::hash(v),
        KIND_TEXT_PAIRS => text_pairs::hash(v),
        kind if is_resource_kind(kind) => mix64(resource_identity(v) ^ kind.rotate_left(32)),
        _ => mix64(0),
    }
}

/// Reduces a 64-bit hash to a non-negative immediate `Int`. Masking to 62 bits
/// keeps it inside the immediate range (`imm_int` shifts left by one), so a hash
/// never boxes, and non-negativity lets the container mask/modulo it directly.
fn hash_to_imm(h: u64) -> Value {
    imm_int((h & 0x3FFF_FFFF_FFFF_FFFF) as i64)
}

/// Structural hash of `v` as a non-negative immediate `Int` (operand consumed).
/// Agrees with [`fai_equal`]: equal values hash equally.
#[unsafe(no_mangle)]
pub extern "C" fn fai_hash(v: Value) -> Value {
    let h = values_hash(v);
    fai_drop(v);
    hash_to_imm(h)
}

/// Structural hash that *borrows* its operand (the caller retains ownership and
/// releases it at its last use), mirroring [`fai_equal_borrowed`].
#[unsafe(no_mangle)]
pub extern "C" fn fai_hash_borrowed(v: Value) -> Value {
    hash_to_imm(values_hash(v))
}

// ---------------------------------------------------------------------------
// The Console capability and its redirectable sink.
// ---------------------------------------------------------------------------

/// Where console output goes. Defaults to stdout; tests redirect to a buffer.
enum Sink {
    Stdout,
    Capture(Vec<u8>),
}

static SINK: Mutex<Sink> = Mutex::new(Sink::Stdout);

/// Redirects console output to an in-memory buffer (for in-process tests).
pub fn capture_start() {
    *SINK.lock().expect("sink") = Sink::Capture(Vec::new());
}

/// Returns the captured output and restores stdout output.
#[must_use]
pub fn capture_take() -> String {
    let mut guard = SINK.lock().expect("sink");
    let text = match &mut *guard {
        Sink::Capture(buf) => String::from_utf8_lossy(&std::mem::take(buf)).into_owned(),
        Sink::Stdout => String::new(),
    };
    *guard = Sink::Stdout;
    text
}

/// `Console.writeLine`: writes a `String` followed by a newline to the sink.
/// Consumes `s` and returns `Unit`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_console_write_line(s: Value) -> Value {
    {
        // SAFETY: `s` is a boxed `String`.
        let bytes = unsafe { string_bytes(s) };
        let mut guard = SINK.lock().expect("sink");
        match &mut *guard {
            Sink::Stdout => {
                use std::io::Write as _;
                let stdout = std::io::stdout();
                let mut lock = stdout.lock();
                let _ = lock.write_all(bytes);
                let _ = lock.write_all(b"\n");
            }
            Sink::Capture(buf) => {
                buf.extend_from_slice(bytes);
                buf.push(b'\n');
            }
        }
    }
    fai_drop(s);
    FAI_UNIT
}

/// `Console.write`: writes a `String` to stdout with no trailing newline (for
/// streaming text output). Consumes `s` and returns `Unit`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_console_write(s: Value) -> Value {
    {
        // SAFETY: `s` is a boxed `String`.
        let bytes = unsafe { string_bytes(s) };
        let mut guard = SINK.lock().expect("sink");
        match &mut *guard {
            Sink::Stdout => {
                use std::io::Write as _;
                let stdout = std::io::stdout();
                let mut lock = stdout.lock();
                let _ = lock.write_all(bytes);
            }
            Sink::Capture(buf) => buf.extend_from_slice(bytes),
        }
    }
    fai_drop(s);
    FAI_UNIT
}

/// `Console.writeError`: writes a `String` followed by a newline to stderr.
/// Consumes `s` and returns `Unit`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_console_write_error(s: Value) -> Value {
    {
        // SAFETY: `s` is a boxed `String`.
        let bytes = unsafe { string_bytes(s) };
        use std::io::Write as _;
        let stderr = std::io::stderr();
        let mut lock = stderr.lock();
        let _ = lock.write_all(bytes);
        let _ = lock.write_all(b"\n");
    }
    fai_drop(s);
    FAI_UNIT
}

/// Builds the `(Int * String)` status pair `Console.readLine` returns: status `0`
/// (a line), `1` (end of input), or `2` (an error), with the line or error
/// message as the payload. The Fai wrapper turns it into
/// `Result (Option String) String`. Consumes `payload`.
fn status_string_pair(status: i64, payload: Value) -> Value {
    compact_value::<0, 2>([fai_box_int(status), payload])
}

/// Reads one line from stdin (without its trailing newline), `None` at end of
/// input — a plain Rust value so it can run on the blocking pool.
fn read_stdin_line() -> Result<Option<String>, String> {
    use std::io::BufRead as _;
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) => Ok(None),
        Ok(_) => {
            if line.ends_with('\n') {
                line.pop();
                if line.ends_with('\r') {
                    line.pop();
                }
            }
            Ok(Some(line))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// `Console.readLine`: reads one line from stdin. Returns an `(Int * String)`
/// pair: status 0 with a line, 1 at EOF, or 2 with an error message. Runs on the
/// blocking pool inside a task and inline otherwise. Consumes its `Unit` argument.
#[unsafe(no_mangle)]
pub extern "C" fn fai_console_read_line(unit: Value) -> Value {
    fai_drop(unit);
    let outcome = if scheduler::in_task() {
        scheduler::run_blocking(Box::new(read_stdin_line))
    } else {
        read_stdin_line()
    };
    match outcome {
        Ok(Some(line)) => status_string_pair(0, make_string(line.as_bytes())),
        Ok(None) => status_string_pair(1, make_string(b"")),
        Err(e) => status_string_pair(2, make_string(e.as_bytes())),
    }
}

/// `Clock.now`: milliseconds since the Unix epoch as an immediate `Int`. Consumes
/// its `Unit` argument.
#[unsafe(no_mangle)]
pub extern "C" fn fai_clock_now(unit: Value) -> Value {
    fai_drop(unit);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    fai_box_int(millis)
}

/// `Clock.localOffset`: the system's current UTC offset in whole seconds as an
/// immediate `Int`. Consumes its `Unit` argument.
#[unsafe(no_mangle)]
pub extern "C" fn fai_clock_local_offset(unit: Value) -> Value {
    fai_drop(unit);
    fai_box_int(local_time::current_offset())
}

/// `Clock.sleep`: pause for `millis` milliseconds, then return `Unit`. Consumes
/// `millis`. Inside a task it parks on the reactor's timer (freeing the worker for
/// other tasks) until the deadline or cancellation; outside any task (no scheduler
/// running) it sleeps the OS thread. Nonpositive durations return immediately.
#[unsafe(no_mangle)]
pub extern "C" fn fai_sleep(millis: Value) -> Value {
    let ms = unbox_int(millis).max(0) as u64;
    fai_drop(millis);
    let dur = std::time::Duration::from_millis(ms);
    if scheduler::in_task() {
        reactor::sleep_for(dur);
    } else {
        std::thread::sleep(dur);
    }
    FAI_UNIT
}

/// `Random.nextInt`: a pseudo-random `Int` in `[0, n)` (`0` for `n <= 0`),
/// atomically advancing a process-global xorshift state. Consumes `n`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_random_next_int(n: Value) -> Value {
    let bound = unbox_int(n);
    fai_drop(n);
    if bound <= 0 {
        return fai_box_int(0);
    }
    let r = random::next();
    fai_box_int((r % bound as u64) as i64)
}

/// Builds the `(Bool * String)` tuple the FileSystem/Env hosts return (a flag and
/// a payload string), which the standard library unwraps into `Result`/`Option`.
/// Consumes `payload`.
fn ok_string_pair(ok: bool, payload: Value) -> Value {
    compact_value::<0, 2>([from_bool(ok), payload])
}

/// `Env.get`: looks up environment variable `name`, returning `(true, value)` or
/// `(false, "")`. Consumes `name`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_env_get(name: Value) -> Value {
    // SAFETY: `name` is a boxed `String`.
    let n = unsafe { string_str(name) }.to_owned();
    let result = match std::env::var(&n) {
        Ok(v) => ok_string_pair(true, make_string(v.as_bytes())),
        Err(_) => ok_string_pair(false, make_string(b"")),
    };
    fai_drop(name);
    result
}

static PROGRAM_ARGS: Mutex<Option<Vec<String>>> = Mutex::new(None);

/// Runs an isolated program with explicit arguments, shared by all its tasks.
/// Restores the host argument source afterwards, including during unwinding.
pub fn with_program_args<T>(args: &[String], run: impl FnOnce() -> T) -> T {
    struct RestoreArgs(Option<Vec<String>>);
    impl Drop for RestoreArgs {
        fn drop(&mut self) {
            *PROGRAM_ARGS.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = self.0.take();
        }
    }
    let previous = PROGRAM_ARGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .replace(args.to_vec());
    let _restore = RestoreArgs(previous);
    run()
}

#[cfg(test)]
mod argument_tests {
    use super::{Mutex, PROGRAM_ARGS, with_program_args};

    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn arguments_are_shared_with_threads_and_restored_after_unwinding() {
        let _guard = SERIAL.lock().unwrap();
        let previous = PROGRAM_ARGS.lock().unwrap().clone();
        let args = vec!["".to_owned(), "two words".to_owned(), "café😀".to_owned()];
        let panic = std::panic::catch_unwind(|| {
            with_program_args(&args, || {
                let child = std::thread::spawn(|| PROGRAM_ARGS.lock().unwrap().clone());
                assert_eq!(child.join().unwrap(), Some(args.clone()));
                panic!("unwind the argument scope");
            });
        });
        assert!(panic.is_err());
        assert_eq!(*PROGRAM_ARGS.lock().unwrap(), previous);
    }
}

fn application_arguments() -> Result<Vec<String>, std::ffi::OsString> {
    let supplied = PROGRAM_ARGS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    match supplied {
        Some(args) => Ok(args),
        None => std::env::args_os().skip(1).map(std::ffi::OsString::into_string).collect(),
    }
}

fn string_arguments(args: &[String]) -> Value {
    let args: Vec<Value> = args.iter().map(|a| make_string(a.as_bytes())).collect();
    cons_list(&args)
}

/// Read only the application's arguments, reporting unrepresentable native
/// text without including any argument contents in the error.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_arguments(unit: Value) -> Value {
    fai_drop(unit);
    match application_arguments() {
        Ok(args) => ok_result(string_arguments(&args)),
        Err(_) => err_result("invalid UTF-8 in command arguments"),
    }
}

/// `Env.args`: explicit worker arguments, or native process arguments after the
/// program name, as a `List String`.
/// Consumes its `Unit` argument.
#[unsafe(no_mangle)]
pub extern "C" fn fai_env_args(unit: Value) -> Value {
    fai_drop(unit);
    let args = application_arguments().unwrap_or_else(|_| {
        std::env::args_os().skip(1).map(|s| s.to_string_lossy().into_owned()).collect()
    });
    string_arguments(&args)
}

// ---------------------------------------------------------------------------
// Entry point.
// ---------------------------------------------------------------------------

/// The process's peak resident set size in KiB, or `None` where it cannot be
/// determined. Read from `/proc/self/status` (`VmHWM`, the high-water mark of
/// resident memory), so it reflects the largest physical-memory footprint reached
/// at any point in the run, not the footprint at the instant of the call.
/// Linux-only; every other platform yields `None`.
#[must_use]
pub fn peak_rss_kib() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        parse_vmhwm_kib(&std::fs::read_to_string("/proc/self/status").ok()?)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Extracts the `VmHWM:` value (peak resident set size, in KiB) from the contents
/// of `/proc/self/status`. Split out from [`peak_rss_kib`] so the line parsing is
/// testable on any platform, not only where `/proc` exists.
#[cfg(any(target_os = "linux", test))]
fn parse_vmhwm_kib(status: &str) -> Option<u64> {
    for line in status.lines() {
        // The line reads `VmHWM:\t   <n> kB`; take the leading numeric field.
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

/// Runs a program: forces the `Runtime` value binding, applies the entry closure
/// (`main : Runtime -> Unit`) to it, drops the result, and reports leaks. Returns
/// a process exit code (0 success, 70 if objects leaked). Consumes both closures.
///
/// `runtime` is the standard library's zero-arity `Runtime` value binding (a
/// static closure forced by applying it to no arguments); `entry` is `main`.
/// Both the AOT `main` (emitted by codegen) and the JIT runner call this.
#[must_use]
pub fn run_entry(entry: Value, runtime: Value) -> i32 {
    // Force the zero-arity `Runtime` value binding (apply to no arguments).
    // SAFETY: `runtime` is a closure of arity 0.
    let runtime_value = unsafe { fai_apply_n(runtime, 0, std::ptr::null()) };
    let args = [runtime_value];
    // SAFETY: `entry` is a closure of arity 1; `args` holds one owned value.
    let result = unsafe { fai_apply_n(entry, 1, args.as_ptr()) };
    finish_run(result)
}

/// Runs a program that uses concurrency: forces the `Runtime` and runs `main` in
/// the scheduler's **root task** (so either may use `scope`/`spawn`/`await`),
/// blocking until the scheduler is quiescent before the leak check. Used in place
/// of [`run_entry`] when the program's reachable effects include `Concurrency`.
#[must_use]
pub fn run_entry_concurrent(entry: Value, runtime: Value) -> i32 {
    finish_run(scheduler::block_on(entry_task(entry, runtime)))
}

fn entry_task(entry: Value, runtime: Value) -> Box<dyn FnOnce() -> Value + Send> {
    Box::new(move || apply(entry, &[apply(runtime, &[])]))
}

/// Run both launch closures in a cancellable root. The worker supervisor
/// owns the sender. Cleanup runs before the final result and leak check.
#[must_use]
pub fn run_entry_cancellable(
    entry: Value,
    runtime: Value,
    cancellation: std::sync::mpsc::Receiver<()>,
) -> i32 {
    finish_run(scheduler::block_on_cancellable(entry_task(entry, runtime), Some(cancellation)))
}

/// Drops a program's result, optionally self-reports peak RSS, and checks for
/// leaks — the shared tail of [`run_entry`]/[`run_entry_concurrent`].
fn finish_run(result: Value) -> i32 {
    fai_drop(result);
    let exit_code = io::take_exit_code();
    // Optional process diagnostics. The benchmark harness measures the
    // child's RSS externally while it is paused at the observation points.
    if std::env::var_os("FAI_REPORT_RSS").is_some()
        && let Some(kib) = peak_rss_kib()
    {
        eprintln!("fai-peak-rss-kib: {kib}");
    }
    let live = live_count();
    if live != 0 {
        eprintln!("fai: memory leak detected: {live} live object(s) at exit");
        return 70;
    }
    exit_code
}

/// C entry shim called from generated `main`: runs the entry closure against the
/// standard library's `Runtime` value binding. Once value cleanup and leak checks
/// finish, the terminating process leaves its free pool mappings to the OS.
/// In-process embedders use [`run_entry`], which keeps ordinary pool cleanup.
#[unsafe(no_mangle)]
pub extern "C" fn fai_run_main(entry: Value, runtime: Value) -> i32 {
    let code = run_entry(entry, runtime);
    POOL.with(|pool| pool.reclaim_on_drop.set(false));
    code
}

/// C entry shim for a concurrent program: runs `main` as the scheduler root task
/// (see [`run_entry_concurrent`]). Generated `main` calls this instead of
/// [`fai_run_main`] when the program uses concurrency.
#[unsafe(no_mangle)]
pub extern "C" fn fai_run_main_concurrent(entry: Value, runtime: Value) -> i32 {
    let code = run_entry_concurrent(entry, runtime);
    POOL.with(|pool| pool.reclaim_on_drop.set(false));
    code
}

// ---------------------------------------------------------------------------
// Marshalling glue for user `foreign` calls. A user foreign function uses a
// plain native ABI rather than the raw Fai value ABI: each `Int`/`Bool` argument
// arrives as an `int64_t`, a `Float` as a `double`, a `String` as a borrowed
// `(const char* ptr, int64_t len)` pair, and `Bytes` as a borrowed
// `(const uint8_t* ptr, int64_t len)` pair; the result is converted back. Codegen
// emits these conversions around the call. (The built-in host capabilities are
// not marshalled — they take/return raw Fai values directly.)
// ---------------------------------------------------------------------------

/// Marshals a Fai `Int` argument to a native `i64` (borrowing it).
#[unsafe(no_mangle)]
pub extern "C" fn fai_marshal_int(v: Value) -> i64 {
    unbox_int(v)
}

/// Marshals a Fai `Float` argument to a native `f64` (borrowing it).
#[unsafe(no_mangle)]
pub extern "C" fn fai_marshal_float(v: Value) -> f64 {
    unbox_float(v)
}

/// Marshals a Fai `Bool` argument to a native `i64` (`0`/`1`, borrowing it). A Fai
/// `Bool` is the immediate `0`/`1`, so this reads the same payload as an `Int`.
#[unsafe(no_mangle)]
pub extern "C" fn fai_marshal_bool(v: Value) -> i64 {
    unbox_int(v)
}

/// A borrowed pointer to a Fai `String` argument's bytes, valid for the duration
/// of the foreign call (the caller keeps the string alive and drops it after).
#[unsafe(no_mangle)]
pub extern "C" fn fai_marshal_string_ptr(v: Value) -> i64 {
    // SAFETY: `v` is a boxed string-like value.
    unsafe { string_bytes(v).as_ptr() as i64 }
}

/// The byte length of a Fai `String` argument (borrowing it).
#[unsafe(no_mangle)]
pub extern "C" fn fai_marshal_string_len(v: Value) -> i64 {
    // SAFETY: `v` is a boxed string-like value.
    unsafe { string_bytes(v).len() as i64 }
}

/// A borrowed pointer to a Fai `Bytes` argument's bytes, valid for the duration
/// of the foreign call (the caller keeps the buffer alive and drops it after).
#[unsafe(no_mangle)]
pub extern "C" fn fai_marshal_bytes_ptr(v: Value) -> i64 {
    // SAFETY: `v` is a boxed `Bytes` value.
    unsafe { bytes_bytes(v).as_ptr() as i64 }
}

/// The byte length of a Fai `Bytes` argument (borrowing it).
#[unsafe(no_mangle)]
pub extern "C" fn fai_marshal_bytes_len(v: Value) -> i64 {
    // SAFETY: `v` is a boxed `Bytes` value.
    unsafe { bytes_bytes(v).len() as i64 }
}

/// Builds a Fai `Bool` from a native `i64` result (`0` is `false`, else `true`).
#[unsafe(no_mangle)]
pub extern "C" fn fai_marshal_bool_result(n: i64) -> Value {
    from_bool(n != 0)
}

/// Builds a fresh Fai `String` by **copying** `len` bytes from a native `ptr` (a
/// foreign String result). Fai copies the result and never frees the returned
/// pointer; any native allocation remains the library's responsibility and must
/// stay readable through the copy.
///
/// # Safety
/// When `ptr` is nonzero and `len` is positive, `ptr` must point to at least
/// `len` readable bytes for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_marshal_string_result(ptr: i64, len: i64) -> Value {
    if ptr == 0 || len <= 0 {
        return make_string(b"");
    }
    // SAFETY: the foreign contract guarantees `len` readable bytes at `ptr`.
    let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
    make_string(bytes)
}

/// Builds a fresh Fai `Bytes` by **copying** `len` bytes from a native `ptr` (a
/// foreign Bytes result). Fai copies the result and never frees the returned
/// pointer; any native allocation remains the library's responsibility and must
/// stay readable through the copy. A null pointer or a nonpositive length yields
/// the empty `Bytes` value.
///
/// # Safety
/// When `ptr` is nonzero and `len` is positive, `ptr` must point to at least
/// `len` readable bytes for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fai_marshal_bytes_result(ptr: i64, len: i64) -> Value {
    if ptr == 0 || len <= 0 {
        return make_bytes(&[]);
    }
    // SAFETY: the foreign contract guarantees `len` readable bytes at `ptr`.
    let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
    make_bytes(bytes)
}

// ---------------------------------------------------------------------------
// Host helpers for the in-process contract runner: build `Int` arguments and
// decode result values without exposing the internal tagging.
// ---------------------------------------------------------------------------

/// Builds a Fai `Int` value from a host `i64` (immediate when it fits, else boxed).
#[must_use]
pub fn make_int(n: i64) -> Value {
    fai_box_int(n)
}

/// Builds an owned Fai `String` from a host UTF-8 string.
#[must_use]
pub fn make_str(text: &str) -> Value {
    make_string(text.as_bytes())
}

/// Reads a Fai `Int` value as a host `i64` (borrowing it; immediate or boxed).
#[must_use]
pub fn read_int(v: Value) -> i64 {
    unbox_int(v)
}

/// Reads a Fai `Float` value as a host `f64` (borrowing it).
#[must_use]
pub fn read_float(v: Value) -> f64 {
    unbox_float(v)
}

/// Applies a closure value to owned arguments (a safe wrapper over
/// [`fai_apply_n`]); the call consumes `closure` and each argument.
#[must_use]
pub fn apply(closure: Value, args: &[Value]) -> Value {
    let argc = args.len() as u64;
    // SAFETY: `closure` is a closure value and `args` holds `argc` owned values;
    // `fai_apply_n` reads exactly `argc` of them.
    unsafe { fai_apply_n(closure, argc, args.as_ptr()) }
}

/// The constructor tag of a data value (borrowing it): a nullary constructor's
/// payload, or a boxed data value's stored tag.
#[must_use]
pub fn data_tag_of(v: Value) -> i64 {
    fai_data_tag(v) >> 1
}

/// Copies a Fai `String`'s bytes into an owned `Vec` (borrowing the value).
#[must_use]
pub fn read_string(v: Value) -> Vec<u8> {
    // SAFETY: `v` is a boxed `String` (valid by the caller's typing).
    unsafe { string_bytes(v).to_vec() }
}

/// A non-returning placeholder for native symbols during pure suite discovery.
/// Native library initializers must not run until a test is selected for execution.
#[must_use]
pub fn discovery_foreign_address() -> *const u8 {
    extern "C" fn unavailable() -> ! {
        eprintln!("native code cannot execute during pure test discovery");
        std::process::abort()
    }
    unavailable as *const u8
}

// ---------------------------------------------------------------------------
// Allocator fuzz/property harness.
// ---------------------------------------------------------------------------

/// Drives the size-class allocator through a sequence of alloc/free operations
/// decoded from `data`, checking its invariants after each step. One harness backs
/// three drivers: the in-crate property test (proptest-generated `data`), the
/// deterministic stress test (fixed `data`), and the cargo-fuzz target (fuzzer
/// `data`) — so all three exercise identical logic.
///
/// The decoded sizes span the pooled classes **and** the large (unpooled)
/// fallback. Invariants, all independent of the debug leak counters so they hold
/// under any build: no two live blocks share an address; every block is 8-aligned
/// and holds at least its requested size; and a unique byte pattern written across
/// each block's payload survives every later operation (verified when the block is
/// freed — every block is eventually freed — so a cell wrongly handed out twice is
/// caught). When the counters are present (a debug build), the live-object count
/// also returns to its starting value once everything is freed.
///
/// Must be called single-threaded (or under the runtime test lock): it touches the
/// process-global live counter and exercises the thread-local pool.
#[cfg(any(test, feature = "fuzzing"))]
#[doc(hidden)]
pub fn run_ops(data: &[u8]) {
    use std::collections::HashSet;

    // Bound the work so a huge fuzzer input cannot make one run pathological.
    const MAX_OPS: usize = 4096;

    let base = live_count();
    // Live blocks: (pointer, requested size, payload sentinel byte).
    let mut live: Vec<(*mut u8, usize, u8)> = Vec::new();
    // Distinct live addresses, to catch a cell handed out while already live.
    let mut addrs: HashSet<usize> = HashSet::new();

    for &b in data.iter().take(MAX_OPS) {
        if !live.is_empty() && b & 0x80 != 0 {
            // Free a live block, verifying its payload first.
            let idx = (b as usize) % live.len();
            let (p, size, sentinel) = live.swap_remove(idx);
            verify_payload(p, size, sentinel);
            addrs.remove(&(p as usize));
            // SAFETY: `p` is a live block from `alloc_obj`, freed exactly once.
            unsafe { free_obj(p) };
        } else {
            // Allocate a block; sizes 32..=664 straddle MAX_POOLED_SIZE (512).
            let size = HEADER_SIZE + ((b & 0x7f) as usize % 80) * SIZE_STEP;
            let p = alloc_obj(size, &FAI_INT_DESC);
            assert_eq!(p as usize % ALIGN, 0, "allocation is not {ALIGN}-aligned");
            assert!(addrs.insert(p as usize), "alloc returned an address already live");
            write_payload(p, size, b);
            live.push((p, size, b));
        }
    }

    // Free everything that remains, verifying each block's payload.
    for (p, size, sentinel) in live.drain(..) {
        verify_payload(p, size, sentinel);
        // SAFETY: `p` is a live block from `alloc_obj`, freed exactly once.
        unsafe { free_obj(p) };
    }
    assert_eq!(live_count(), base, "every allocation was freed");
}

/// Fills a block's payload (`[HEADER_SIZE, size)`) with `byte`.
#[cfg(any(test, feature = "fuzzing"))]
fn write_payload(p: *mut u8, size: usize, byte: u8) {
    // SAFETY: `p` points to at least `size` writable bytes.
    unsafe {
        for off in HEADER_SIZE..size {
            p.add(off).write(byte);
        }
    }
}

/// Asserts a block's payload still holds `byte` everywhere (no corruption from a
/// later overlapping allocation).
#[cfg(any(test, feature = "fuzzing"))]
fn verify_payload(p: *const u8, size: usize, byte: u8) {
    // SAFETY: `p` points to at least `size` readable bytes.
    unsafe {
        for off in HEADER_SIZE..size {
            assert_eq!(p.add(off).read(), byte, "payload corrupted at offset {off}");
        }
    }
}

/// The M:N green-thread scheduler that runs a Fai program's concurrent tasks.
mod scheduler;
pub use process::{HostOutput, host_output};
pub use scheduler::block_on_cancellable;

pub mod allocation_stats;
mod data_header;
mod large_pages;
mod local_time;
#[cfg(feature = "native-libraries")]
pub mod native_libraries;
#[cfg(test)]
mod prefix_tests;
mod random;
mod structural;
#[cfg(feature = "native-libraries")]
pub mod worker_limits;
pub use data_header::{
    COMPACT_DATA, COMPACT_FIELDS_OFFSET, COMPACT_FIELDS_SHIFT, COMPACT_SCALARS_SHIFT,
    COMPACT_TAG_SHIFT, compact_data_metadata, data_header_size,
};
use data_header::{
    DataLayout, DataShape, data_len, data_offset, data_scalars, data_tag as object_data_tag,
    header_word, object_kind, object_size,
};
mod slab;

/// The network I/O reactor (readiness-driven non-blocking sockets over `mio`).
mod handler_data;
mod reactor;
mod receive_cache;

pub mod compression;
/// File-handle capabilities (progressive reading/writing over the blocking pool).
mod io;
mod json_document;
mod path;
pub mod regex_engine;
mod text_pairs;
pub use compression::{fai_compression_create, fai_compression_step};
pub use handler_data::{fai_net_handler_array, fai_net_handler_slot};
pub use json_document::{
    fai_json_document_copy_members_borrowed, fai_json_document_encode_borrowed,
    fai_json_document_parse_borrowed, fai_json_document_unique_borrowed,
};
pub use path::{
    fai_path_components, fai_path_is_absolute_borrowed, fai_path_operation, fai_path_valid_borrowed,
};
pub use regex_engine::{
    fai_regex_byte_index, fai_regex_compile, fai_regex_escape, fai_regex_find_bytes,
    fai_regex_find_text, fai_regex_names, fai_regex_probe_bytes, fai_regex_probe_text,
    fai_regex_slice, fai_regex_slice_borrowed, fai_regex_slice_parts,
    fai_regex_slice_parts_borrowed, fai_regex_test_bytes, fai_regex_test_text,
};
pub use text_pairs::{
    fai_text_pairs_contains_borrowed, fai_text_pairs_from_list, fai_text_pairs_from_ranges,
    fai_text_pairs_from_ranges_parts, fai_text_pairs_get, fai_text_pairs_get_all,
    fai_text_pairs_get_all_borrowed, fai_text_pairs_get_borrowed, fai_text_pairs_is_empty,
    fai_text_pairs_is_empty_borrowed, fai_text_pairs_render_list,
    fai_text_pairs_render_list_borrowed, fai_text_pairs_render_rows,
    fai_text_pairs_render_rows_borrowed, fai_text_pairs_to_list,
};

mod crypto;
mod process;
mod terminal;
pub use process::{
    fai_process_close, fai_process_end_input, fai_process_next, fai_process_start,
    fai_process_status, fai_process_stop, fai_process_write, fai_system_child_ids,
    fai_system_detach, fai_system_forward, fai_system_run_foreground,
};
pub use scheduler::fai_cleanup;
pub use terminal::{
    fai_terminal_close, fai_terminal_open, fai_terminal_poll, fai_terminal_size,
    fai_terminal_write, fai_text_graphemes, fai_text_width, fai_text_width_raw,
};
/// The TLS engine (sans-I/O rustls) backing the `Tls` capability.
mod tls;
pub use crypto::{
    fai_crypto_blake3, fai_crypto_equal, fai_crypto_hmac_sha256, fai_crypto_pbkdf2_sha256,
    fai_crypto_random, fai_crypto_scram_password, fai_crypto_sha256,
};
pub use reactor::fai_net_peer;
pub use tls::fai_tls_server_endpoint;

/// SQLite resource ownership and the native database capability.
mod sqlite;

pub use sqlite::{
    fai_sqlite_begin, fai_sqlite_close, fai_sqlite_columns, fai_sqlite_commit, fai_sqlite_execute,
    fai_sqlite_finish, fai_sqlite_next, fai_sqlite_open, fai_sqlite_query, fai_sqlite_rollback,
};

// The scheduler's C-ABI entry points (the `Concurrency` capability), re-exported at
// the crate root so generated code and the JIT symbol registry reach them as
// `fai_*` like every other runtime primitive.
pub use scheduler::{
    fai_await, fai_block_on, fai_cancel, fai_channel, fai_close, fai_recv, fai_scope, fai_send,
    fai_spawn,
};

// The network reactor's C-ABI entry points (the `Net` capability), re-exported at
// the crate root so generated code and the JIT symbol registry reach them as
// `fai_*` like every other runtime primitive.
pub use reactor::{
    fai_net_accept, fai_net_close, fai_net_connect, fai_net_driver_available, fai_net_listen,
    fai_net_listen_reuse_port, fai_net_local_port, fai_net_recv, fai_net_send, fai_net_send_many,
    fai_net_start_reader, fai_udp_bind, fai_udp_close, fai_udp_local_port, fai_udp_recv,
    fai_udp_send,
};

// The file-handle C-ABI entry points (the progressive `FileSystem` operations),
// re-exported at the crate root so generated code and the JIT symbol registry
// reach them as `fai_*` like every other runtime primitive.
pub use io::{
    fai_file_close_reader, fai_file_close_writer, fai_file_flush, fai_file_open_append,
    fai_file_open_read, fai_file_open_write, fai_file_open_writer, fai_file_read,
    fai_file_read_bytes, fai_file_read_chunk, fai_file_seek, fai_file_sync, fai_file_write,
    fai_file_write_bytes, fai_file_write_chunk, fai_fs_close_directory, fai_fs_location,
    fai_fs_metadata, fai_fs_mutate, fai_fs_next_directory, fai_fs_open_directory, fai_fs_same_file,
    fai_fs_temp_close, fai_fs_temp_create, fai_fs_temp_path, fai_fs_temp_persist,
    fai_fs_temp_writer, fai_local_accept, fai_local_bind, fai_local_close, fai_local_connect,
    fai_local_input, fai_local_output, fai_local_read, fai_local_unlink, fai_local_write,
    fai_system_executable, fai_system_exit_code, fai_system_host, fai_system_mode,
    fai_system_nanos, fai_system_permissions, fai_system_pid, fai_system_sha256_file,
    fai_system_terminal, fai_system_try_lock, fai_system_unlock,
};

// The TLS engine's C-ABI entry points (the `Tls` capability), re-exported at the
// crate root so generated code and the JIT symbol registry reach them as `fai_*`.
pub use tls::{
    fai_tls_client, fai_tls_client_with_roots, fai_tls_close, fai_tls_feed_incoming,
    fai_tls_read_plaintext, fai_tls_server, fai_tls_state, fai_tls_take_outgoing,
    fai_tls_write_plaintext,
};

#[cfg(test)]
mod alloc_tests;
#[cfg(test)]
mod array_drop_tests;
#[cfg(test)]
mod array_repeat_tests;
#[cfg(test)]
mod array_tests;
#[cfg(test)]
mod ascii_strings;
#[cfg(test)]
mod buffer_noop_tests;
#[cfg(test)]
mod bytes_binary_tests;
#[cfg(test)]
mod bytes_concat_many_tests;
#[cfg(test)]
mod bytes_concat_tests;
#[cfg(test)]
mod bytes_conversion_tests;
#[cfg(test)]
mod bytes_read_tests;
#[cfg(test)]
mod bytes_slice_tests;
#[cfg(test)]
mod drop_work_tests;
#[cfg(test)]
mod hash_tests;
#[cfg(test)]
mod intrinsic_closure_tests;
#[cfg(test)]
mod linear_drop_tests;
#[cfg(test)]
mod marshal_bytes_tests;
#[cfg(test)]
mod pair_ops_tests;
#[cfg(test)]
mod proptests;
#[cfg(test)]
mod regex_slice_tests;
#[cfg(test)]
mod reuse_tests;
#[cfg(test)]
mod scalar_proptests;
#[cfg(test)]
mod shared_rc_tests;
#[cfg(test)]
mod string_find_tests;
#[cfg(test)]
mod string_indices;
#[cfg(test)]
mod string_join_tests;
#[cfg(test)]
mod string_tests;
#[cfg(test)]
mod tests;
