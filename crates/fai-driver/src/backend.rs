//! The native backend: the content-addressed object cache, reachability from
//! `main`, AOT linking, and the in-process JIT runner.
//!
//! [`object_code`] is the cache unit (one relocatable object per definition);
//! salsa's dependency tracking gives the per-function cache hit — editing one
//! definition's body re-runs only its `object_code`. [`build_native`] computes
//! the closure reachable from `main`, codegens it, and links the cached objects
//! with the embedded runtime archive; [`jit_run_program`] compiles the same
//! closure in memory and runs it.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use camino::{Utf8Path, Utf8PathBuf};
use fai_codegen::{JitProgram, main_object, object_for_def, reuse_object_for_def};
use fai_core::ir::{FnAbi, LoweredDef};
use fai_core::wire::{TestWireBundle, WireBundle, WireDef, WireDefId, def_to_wire, from_wire};
use fai_core::{core, helper_inlined};
use fai_db::{Db, Diag, SourceFile};
use fai_diagnostics::wire::{DiagnosticWire, to_wire};
use fai_diagnostics::{Diagnostic, SCHEMA_VERSION, Severity, render_human};
use fai_rc::{
    BorrowSig, borrow_signature, combined_lowered, entry_bounds, forwards_to, member_wrapper,
    mutual_groups, rc_emit, rc_lowered, result_facts, reuse_signature,
};
use fai_resolve::{DefId, ModuleName, module_defs, module_name};
use fai_span::SpanResolver;
use fai_syntax::Symbol;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use crate::{LINK_FAILED, NO_ENTRY_POINT, semantic_diagnostics, tooling_span};

/// A rayon thread pool whose workers have a large stack, for the recursive
/// compiler passes (lowering, reference counting, code generation). Those passes
/// walk a definition's syntax/IR by native recursion, so a deeply nested
/// expression — a long arithmetic or `++` chain flattens to hundreds of nested
/// A-normal-form bindings — would overflow a default (2 MiB) worker stack. The
/// passes are intricate backward analyses, not tail-recursive, so a roomy worker
/// stack is simpler and safer than rewriting each to an explicit worklist. The
/// per-definition codegen runs `install`ed on this pool; nested rayon work
/// inherits it, so a single `install` at each parallel region suffices. Built
/// once and reused (its size matches the available parallelism).
pub fn compile_pool() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .stack_size(64 * 1024 * 1024)
            .build()
            .expect("build the compiler thread pool")
    })
}

/// The runtime static archive, built by `build.rs` and linked into executables.
const RUNTIME_ARCHIVE: &[u8] = include_bytes!(env!("FAI_RUNTIME_ARCHIVE"));

/// The system libraries the runtime archive must be linked against on this host,
/// as reported by `rustc --print native-static-libs` at build time (see
/// `build.rs`). Whitespace-separated, in the linker's own flag syntax
/// (`-lpthread …` for Unix `cc`, `kernel32.lib …` for MSVC `link.exe`).
const RUNTIME_NATIVE_LIBS: &str = env!("FAI_RUNTIME_NATIVE_LIBS");

// Non-system import libraries travel inside the compiler, just like the runtime
// archive. A relocated executable never needs its original Cargo directories.
include!(concat!(env!("OUT_DIR"), "/runtime_libraries.rs"));

/// Names of the non-system native libraries embedded in this compiler.
pub(crate) fn runtime_library_names() -> Vec<&'static str> {
    RUNTIME_LIBRARIES.iter().map(|(name, _)| *name).collect()
}

/// The required entry-point name.
const ENTRY: &str = "main";

/// The standard library's default `Runtime` value binding, applied to `main` by
/// the entry trampoline when the entry file defines no `runtime` builder.
const RUNTIME_VALUE: &str = "defaultRuntime";

/// The optional user `Runtime` builder: a zero-arity binding named `runtime` in
/// the entry file. When present it overrides [`RUNTIME_VALUE`], so a program can
/// hand `main` an extended capability bundle (its own foreign-backed capabilities
/// composed with the public defaults).
const USER_RUNTIME: &str = "runtime";

/// The `Runtime` value binding's definition, supplied to `main` by the entry
/// trampoline. It is not referenced from `main`'s body (the trampoline injects
/// it), so the backend seeds it as a second reachability root.
///
/// Prefers a `runtime` builder in the **entry file** (a user-supplied bundle),
/// falling back to the standard library's `defaultRuntime`. `None` only if neither
/// exists (a standard library without `defaultRuntime`).
pub(crate) fn runtime_root(db: &dyn Db, file: SourceFile) -> Option<DefId> {
    let user = Symbol::intern(USER_RUNTIME);
    if module_defs(db, file).get(user).is_some() {
        return Some(DefId::new(file.source(db), user));
    }
    let prelude = fai_resolve::prelude_module_file(db)?;
    let name = Symbol::intern(RUNTIME_VALUE);
    module_defs(db, prelude).get(name)?;
    Some(DefId::new(prelude.source(db), name))
}

/// The versioned, collision-free native symbol base for a definition.
#[must_use]
pub fn symbol_base(db: &dyn Db, def: DefId) -> String {
    mangle(&module_label(db, def), def.name.as_str())
}

/// A definition's module display label (or a fallback), used for mangling.
pub(crate) fn module_label(db: &dyn Db, def: DefId) -> String {
    let Some(file) = db.source_file(def.file) else {
        return "M".to_owned();
    };
    let label =
        module_name(db, file).map_or_else(|| "M".to_owned(), |ModuleName(s)| s.as_str().to_owned());
    let package = match file.origin(db) {
        fai_db::SourceOrigin::Package(id) => fai_db::package_environment(db, id).map_or_else(
            || format!("unregistered:{}", id.index()),
            |package| package.key(db).clone(),
        ),
        _ if matches!(file.role(db), fai_db::SourceRole::Library) => return label,
        fai_db::SourceOrigin::User => "legacy".to_owned(),
        fai_db::SourceOrigin::StandardLibrary => "std".to_owned(),
    };
    let role = match file.role(db) {
        fai_db::SourceRole::Library => "library".to_owned(),
        fai_db::SourceRole::Test => "test".to_owned(),
        fai_db::SourceRole::Executable(name) => format!("executable:{name}"),
    };
    let mut hash = blake3::Hasher::new();
    hash.update(b"fai.package-symbol.v1\0");
    hash.update(&(package.len() as u64).to_le_bytes());
    hash.update(package.as_bytes());
    hash.update(role.as_bytes());
    format!("package:{}:{label}", hash.finalize().to_hex())
}

/// Builds the backend symbol base from a module label and a binding name. Pure,
/// so a database-free worker reconstructs identical names from the wire bundle.
///
/// Both parts are sanitized: the result names a symbol *and* an on-disk object
/// file, so it must be a valid identifier and a valid file name on every OS.
/// Each component escapes underscores and every byte except lowercase ASCII
/// letters and digits as `_xNN`. Thus `__` occurs only at component boundaries
/// and generated suffixes, and even case-insensitive filesystems distinguish
/// source names that differ only in case. The `fai2_` prefix versions the format.
pub(crate) fn mangle(module_label: &str, name: &str) -> String {
    format!("fai2_{}__{}", sanitize_ident(module_label), sanitize_ident(name))
}

/// Escapes a string to an identifier- and file-name-safe form: ASCII
/// lowercase letters and digits pass through; every other byte becomes `_xNN`.
fn sanitize_ident(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_lowercase() || b.is_ascii_digit() {
            out.push(b as char);
        } else {
            let _ = write!(out, "_x{b:02x}");
        }
    }
    out
}

#[cfg(test)]
mod symbol_tests {
    use super::*;

    fn package_symbol(key: &str, role: fai_db::SourceRole, extra_registration: bool) -> String {
        let mut db = fai_db::FaiDatabase::new();
        if extra_registration {
            db.register_package("unrelated".into());
        }
        let package = db.register_package(key.into());
        let id = db.add_source_scoped(
            "Same.fai".into(),
            "module Same\nlet value = 1\n".into(),
            fai_db::SourceOrigin::Package(package),
            role,
        );
        symbol_base(&db, DefId::new(id, Symbol::intern("value")))
    }

    #[test]
    fn different_packages_have_different_native_symbols() {
        assert_ne!(
            package_symbol("left", fai_db::SourceRole::Library, false),
            package_symbol("right", fai_db::SourceRole::Library, false)
        );
    }

    #[test]
    fn package_symbol_identity_does_not_depend_on_registration_order() {
        assert_eq!(
            package_symbol("same", fai_db::SourceRole::Library, false),
            package_symbol("same", fai_db::SourceRole::Library, true)
        );
    }

    #[test]
    fn executable_scope_is_part_of_native_symbol_identity() {
        assert_ne!(
            package_symbol("same", fai_db::SourceRole::Executable("one".into()), false),
            package_symbol("same", fai_db::SourceRole::Executable("two".into()), false)
        );
    }

    #[test]
    fn operator_escape_does_not_collide_with_an_identifier() {
        assert_ne!(mangle("A", "+"), mangle("A", "_x2b"));
    }

    #[test]
    fn module_and_member_boundaries_are_unambiguous() {
        assert_ne!(mangle("A_b", "c"), mangle("A", "b_c"));
    }

    #[test]
    fn generated_suffixes_do_not_collide_with_user_names() {
        assert_ne!(format!("{}__closure", mangle("A", "f")), mangle("A", "f__closure"));
    }

    #[test]
    fn case_distinctions_survive_case_insensitive_filesystems() {
        assert_ne!(mangle("A", "caseA").to_lowercase(), mangle("A", "casea").to_lowercase());
    }

    mod proptests {
        use proptest::prelude::*;

        use super::*;

        fn decode(encoded: &str) -> String {
            let mut bytes = Vec::new();
            let mut rest = encoded;
            while !rest.is_empty() {
                if rest.starts_with("_x") {
                    bytes.push(u8::from_str_radix(&rest[2..4], 16).unwrap());
                    rest = &rest[4..];
                } else {
                    bytes.push(rest.as_bytes()[0]);
                    rest = &rest[1..];
                }
            }
            String::from_utf8(bytes).unwrap()
        }

        proptest! {
            #[test]
            fn native_names_are_reversible_and_file_safe(module in any::<String>(), name in any::<String>()) {
                let symbol = mangle(&module, &name);
                prop_assert!(symbol.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'));
                let (left, right) = symbol.strip_prefix("fai2_").unwrap().split_once("__").unwrap();
                prop_assert_eq!(decode(left), module);
                prop_assert_eq!(decode(right), name);
                prop_assert!(!left.contains("__") && !right.contains("__"));
            }
        }
    }
}

/// A definition's runtime arity: its source parameters plus the leading offset
/// evidence its (row-polymorphic) type requires. Read from the binding and the
/// signature, both body-edit-stable, so the codegen firewall stays intact.
#[salsa::tracked]
pub fn def_arity(db: &dyn Db, file: SourceFile, name: Symbol) -> usize {
    let source_params = fai_core::abi::source_param_count(db, file, name);
    let def = DefId::new(file.source(db), name);
    let evidence = fai_core::representation::definition_scheme(db, def)
        .map_or(0, |scheme| fai_types::evidence_count(&scheme));
    source_params + evidence
}

pub(crate) fn arity_of(db: &dyn Db, def: DefId) -> usize {
    db.source_file(def.file).map_or(0, |f| def_arity(db, f, def.name))
}

/// A definition's native calling-convention shape: which runtime parameters carry
/// an unboxed `Float` (raw `f64` bits) and whether the result is an unboxed
/// `Float`. Derived from the *signature* (peeling the syntactic source-parameter
/// count off the type; leading offset-evidence parameters are integers, never
/// floats) so it is body-edit-stable, preserving the codegen firewall: a caller's
/// object depends on a callee's signature, not its body. Tracked (like
/// [`def_arity`]) so its memoization boundary keeps a dependent's recompute
/// independent of unrelated edits.
#[salsa::tracked]
pub fn float_abi(db: &dyn Db, file: SourceFile, name: Symbol) -> Arc<FnAbi> {
    // The native calling-convention shape is computed once, in `fai-core`, so the
    // SROA pass (`fai-rc`) and code generation agree on every definition's ABI.
    fai_core::abi::abi(db, file, name)
}

pub(crate) fn abi_of(db: &dyn Db, def: DefId) -> FnAbi {
    db.source_file(def.file).map_or_else(FnAbi::default, |f| (*float_abi(db, f, def.name)).clone())
}

/// A definition's per-parameter borrow flags — the same [`borrow_signature`] the
/// reference-count pass uses to place a caller's drops — so a direct caller knows
/// which boxed scalar arguments it must release after the call (a borrowed
/// parameter is lent, not consumed). A definition with no source file (a synthetic
/// combined loop) borrows nothing.
pub(crate) fn borrows_of(db: &dyn Db, def: DefId) -> Vec<bool> {
    db.source_file(def.file).map_or_else(Vec::new, |f| borrow_signature(db, f, def.name).0)
}

/// The cached relocatable object for one definition (the content-addressed cache
/// unit; see [`build_native`]).
///
/// Declared LRU-capable (`lru = 0` is unbounded, so the one-shot CLI and tests
/// are unaffected); the long-lived daemon caps it via
/// [`set_object_cache_capacity`] so these large, on-disk-backed object blobs do
/// not accumulate without bound. An evicted entry is re-read from the on-disk
/// cache (or regenerated), so eviction only trades memory for that lookup.
#[salsa::tracked(lru = 0)]
pub fn object_code(db: &dyn Db, file: SourceFile, name: Symbol, concurrent: bool) -> Arc<Vec<u8>> {
    // The emit-ready lowering: reuse tokens forwarded into accepting callees. The
    // primary object never includes the token-taking entry (that is a separate,
    // forward-reachability-gated object), so it stays a pure function of the
    // definition (the cache firewall).
    let lowered = rc_emit(db, file, name);
    let namer = |d: DefId| symbol_base(db, d);
    let metadata = CallMetadata::new(db, file, name);
    let arity = |d| metadata.arity(d);
    let abi = |d| metadata.abi(d);
    let borrows = |d| metadata.borrows(d);
    let entry_of = |d: DefId| bounds_entry_of(db, d);
    let result_of = |d: DefId| bounds_result_of(db, d);
    let bce =
        fai_codegen::Bce { entry_of: &entry_of, result_of: &result_of, shadow: false, concurrent };
    Arc::new(object_for_def(&lowered, &namer, &arity, &abi, &borrows, &bce))
}

/// Whether code generation runs the bounds-check-elimination **shadow check**: an
/// elided check is retained but routed to a distinct abort, so a generated program
/// surfaces any unsound elision as a loud failure instead of a silent
/// out-of-bounds access. Off in normal builds; enabled only by soundness tests
/// (via [`set_bce_shadow`]). Read on the in-process JIT-run path, which compiles
/// fresh (no cached objects), so toggling it never poisons the object cache.
static BCE_SHADOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Enables or disables the bounds-check-elimination shadow check (tests only).
pub fn set_bce_shadow(on: bool) {
    BCE_SHADOW.store(on, Ordering::Relaxed);
}

fn bce_shadow() -> bool {
    BCE_SHADOW.load(Ordering::Relaxed)
}

/// This definition's inferred entry-fact signature, including generated fusion loops:
/// difference constraints over its parameters that bounds-check elimination seeds
/// at the function entry.
pub(crate) fn bounds_entry_of(db: &dyn Db, def: DefId) -> fai_core::BoundSig {
    db.source_file(def.file)
        .map_or_else(fai_core::BoundSig::default, |f| (*entry_bounds(db, f, def.name)).clone())
}

/// A definition's inferred result-fact signature, including fusion builders: its
/// result's length/bounds relative to its parameters, consulted at a call site.
pub(crate) fn bounds_result_of(db: &dyn Db, def: DefId) -> fai_core::ResultSig {
    db.source_file(def.file)
        .map_or_else(fai_core::ResultSig::default, |f| (*result_facts(db, f, def.name)).clone())
}

/// The arity and ABI of each synthesized deforestation loop a definition's body
/// direct-calls (its own `fuse#…` loops), so the cached object marshals those
/// register-ABI calls correctly.
fn fusion_loop_abis(
    db: &dyn Db,
    file: SourceFile,
    name: Symbol,
) -> FxHashMap<DefId, (usize, FnAbi)> {
    fai_core::fuse_def(db, file, name)
        .loops
        .iter()
        .map(|fl| (fl.lowered.def, (fl.arity, fl.abi.clone())))
        .collect()
}

/// Call metadata shared by object emission and its persistent cache key. A
/// synthetic loop has no source signature, so its generated ABI takes precedence.
pub(crate) struct CallMetadata<'db> {
    db: &'db dyn Db,
    loops: FxHashMap<DefId, (usize, FnAbi)>,
}

impl<'db> CallMetadata<'db> {
    pub(crate) fn new(db: &'db dyn Db, file: SourceFile, name: Symbol) -> Self {
        Self { db, loops: fusion_loop_abis(db, file, name) }
    }

    pub(crate) fn arity(&self, def: DefId) -> usize {
        self.loops.get(&def).map_or_else(|| arity_of(self.db, def), |x| x.0)
    }

    pub(crate) fn abi(&self, def: DefId) -> FnAbi {
        self.loops.get(&def).map_or_else(|| abi_of(self.db, def), |x| x.1.clone())
    }

    pub(crate) fn borrows(&self, def: DefId) -> Vec<bool> {
        if self.loops.contains_key(&def) { Vec::new() } else { borrows_of(self.db, def) }
    }
}

/// The cached relocatable object holding only a definition's token-taking
/// specialized entry (`{base}__reuse`). A separate cache unit from
/// [`object_code`] so the primary object stays forwarding-independent; linked
/// only where a reachable caller forwards reuse tokens to this definition.
#[salsa::tracked(lru = 0)]
pub fn reuse_object_code(
    db: &dyn Db,
    file: SourceFile,
    name: Symbol,
    concurrent: bool,
) -> Arc<Vec<u8>> {
    let lowered = rc_emit(db, file, name);
    let namer = |d: DefId| symbol_base(db, d);
    let metadata = CallMetadata::new(db, file, name);
    let arity = |d| metadata.arity(d);
    let abi = |d| metadata.abi(d);
    let borrows = |d| metadata.borrows(d);
    let entry_of = |d: DefId| bounds_entry_of(db, d);
    let result_of = |d: DefId| bounds_result_of(db, d);
    let bce =
        fai_codegen::Bce { entry_of: &entry_of, result_of: &result_of, shadow: false, concurrent };
    Arc::new(reuse_object_for_def(&lowered, &namer, &arity, &abi, &borrows, &bce))
}

/// The definitions a reachable caller forwards reuse tokens to — the definitions
/// whose token-taking specialized entry must be emitted and linked. Computed from
/// the emit-ready lowerings of the reachable set (each forwarding call records its
/// callee), so a definition that accepts tokens but is never forwarded to gets no
/// specialized entry. Deterministically ordered.
fn forward_targets(db: &dyn Db, reachable: &[DefId]) -> Vec<DefId> {
    let mut seen = FxHashSet::default();
    let mut order = Vec::new();
    for &def in reachable {
        let Some(file) = db.source_file(def.file) else { continue };
        for callee in forwards_to(&rc_emit(db, file, def.name)) {
            if seen.insert(callee) {
                order.push(callee);
            }
        }
    }
    order
}

/// Bounds the number of cached [`object_code`] blobs the database keeps in
/// memory (0 = unbounded). The least-recently-used entries above the cap are
/// evicted at the next revision; each is cheaply recoverable from the on-disk
/// cache. Used by the daemon to keep its warm database's footprint bounded.
pub fn set_object_cache_capacity(db: &mut dyn Db, capacity: usize) {
    object_code::set_lru_capacity(db, capacity);
}

/// Whether `file` defines an entry `main`.
fn has_main(db: &dyn Db, file: SourceFile) -> bool {
    module_defs(db, file).get(Symbol::intern(ENTRY)).is_some()
}

/// The definitions reachable from `file`'s `main`, in discovery order. Follows
/// `Global` references in the lowered code (so prelude helpers, which resolution
/// records as builtins, are included).
#[must_use]
pub fn reachable_defs(db: &dyn Db, file: SourceFile) -> Vec<DefId> {
    let entry = DefId::new(file.source(db), Symbol::intern(ENTRY));
    let mut seen = FxHashSet::default();
    let mut order = Vec::new();
    // `main` plus the `Runtime` value binding the entry trampoline forces and
    // applies to it; the latter is not referenced from any reachable body.
    let mut stack = vec![entry];
    if let Some(runtime) = runtime_root(db, file) {
        stack.push(runtime);
    }
    while let Some(def) = stack.pop() {
        if !seen.insert(def) {
            continue;
        }
        order.push(def);
        if let Some(file) = db.source_file(def.file) {
            for callee in helper_inlined(db, file, def.name).referenced_globals() {
                if !seen.contains(&callee) {
                    stack.push(callee);
                }
            }
        }
    }
    order
}

/// The definitions reachable from a set of root references, in discovery order,
/// excluding a set of synthesized defs that are supplied directly (not via
/// `core`). Used to gather a contract harness's real callees.
#[must_use]
pub(crate) fn reachable_from_roots(
    db: &dyn Db,
    roots: &[DefId],
    exclude: &FxHashSet<DefId>,
) -> Vec<DefId> {
    let mut seen = exclude.clone();
    let mut order = Vec::new();
    let mut stack: Vec<DefId> = roots.iter().copied().filter(|d| !exclude.contains(d)).collect();
    while let Some(def) = stack.pop() {
        if !seen.insert(def) {
            continue;
        }
        order.push(def);
        if let Some(file) = db.source_file(def.file) {
            for callee in helper_inlined(db, file, def.name).referenced_globals() {
                if !seen.contains(&callee) {
                    stack.push(callee);
                }
            }
        }
    }
    order
}

/// The mutual-recursion flattening applied to a reachable set: each member is
/// replaced by a wrapper that calls its group's combined function, and one
/// combined function (a flattened loop) is added per group. The combined
/// functions are not source-backed, so they are reference-counted in memory (via
/// [`rc_lowered`], like contract harnesses) rather than through the cached
/// `object_code` query, and built at assembly time like the `fai_main` trampoline.
struct ProgramGroups {
    /// Reachable group members, each mapped to its (reference-counted) wrapper.
    wrappers: FxHashMap<DefId, LoweredDef>,
    /// The combined loop functions (reference-counted), one per group.
    combined: Vec<LoweredDef>,
    /// The arity of each synthetic combined function (its callers need it to make
    /// a saturated direct call); these definitions have no source binding.
    arity: FxHashMap<DefId, usize>,
}

impl ProgramGroups {
    /// Whether `def` is a group member (so its normal object/def is replaced by a
    /// wrapper).
    fn is_member(&self, def: DefId) -> bool {
        self.wrappers.contains_key(&def)
    }
}

/// Reference-counts a synthetic entry with an all-owned signature, including
/// the combined loop behind a mutual-recursion group's wrappers.
fn rc_owned(db: &dyn Db, lowered: &LoweredDef) -> LoweredDef {
    let n = lowered.entry().params.len();
    rc_lowered(db, lowered, &BorrowSig(vec![false; n]))
}

/// The synthesized deforestation loops for a reachable set: one self-tail-recursive
/// loop per fused pipeline, reference-counted in memory (like the mutual-recursion
/// combined loops) and emitted at assembly time. They have no source binding, so
/// they are invisible to source-level reachability and carried here instead.
pub(crate) struct ProgramFusion {
    /// The reference-counted loops (deduplicated), in discovery order.
    pub(crate) loops: Vec<LoweredDef>,
    /// Each loop's native ABI (raw scalars for `Int`/`Float` state), for direct
    /// callers and code generation.
    pub(crate) abi: FxHashMap<DefId, FnAbi>,
    /// Each loop's runtime arity.
    pub(crate) arity: FxHashMap<DefId, usize>,
}

/// Gathers the synthesized fusion loops introduced when compiling a reachable set:
/// each reachable definition contributes the loops its pipelines fused to.
pub(crate) fn program_fusion(db: &dyn Db, reachable: &[DefId]) -> ProgramFusion {
    let mut loops = Vec::new();
    let mut abi = FxHashMap::default();
    let mut arity = FxHashMap::default();
    let mut seen = FxHashSet::default();
    for &def in reachable {
        let Some(file) = db.source_file(def.file) else { continue };
        for fl in &fai_core::fuse_def(db, file, def.name).loops {
            if seen.insert(fl.lowered.def) {
                loops.push(rc_owned(db, &fl.lowered));
                abi.insert(fl.lowered.def, fl.abi.clone());
                arity.insert(fl.lowered.def, fl.arity);
            }
        }
    }
    ProgramFusion { loops, abi, arity }
}

/// Computes the mutual-recursion flattening for a reachable set: the wrappers for
/// reachable group members and the combined loop for each such group.
fn program_groups(db: &dyn Db, reachable: &[DefId]) -> ProgramGroups {
    let mut wrappers = FxHashMap::default();
    let mut combined = Vec::new();
    let mut arity = FxHashMap::default();
    let mut seen = FxHashSet::default();
    for &def in reachable {
        let Some(file) = db.source_file(def.file) else { continue };
        let groups = mutual_groups(db, file);
        let Some(group) = groups.group_of(def) else { continue };
        // Callers lend the member's borrowed arguments. The wrapper acquires
        // its own references before passing them to the all-owned loop.
        let wrapper = member_wrapper(db, file, def, group);
        let signature = borrow_signature(db, file, def.name);
        wrappers.insert(def, rc_lowered(db, &wrapper, &signature));
        if seen.insert(group.combined) {
            combined.push(rc_owned(db, &combined_lowered(db, file, group)));
            arity.insert(group.combined, group.arity);
        }
    }
    ProgramGroups { wrappers, combined, arity }
}

/// Collects the diagnostics that must be clean before codegen: each reachable
/// file's parse/resolve/type diagnostics plus each reachable definition's
/// lowering diagnostics (e.g. unsupported-construct `FAI7001`).
pub(crate) fn precompile_diagnostics(db: &dyn Db, reachable: &[DefId]) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let mut files = FxHashSet::default();
    for def in reachable {
        let Some(file) = db.source_file(def.file) else { continue };
        let source = file.source(db);
        for d in core::accumulated::<Diag>(db, file, def.name) {
            if d.0.primary.source() == source {
                out.push(d.0.clone());
            }
        }
        if files.insert(source) {
            out.extend(semantic_diagnostics(db, file));
        }
    }
    out.sort_by(|a, b| {
        (a.primary.start().raw(), a.code.as_str()).cmp(&(b.primary.start().raw(), b.code.as_str()))
    });
    out.dedup_by(|a, b| {
        a.code == b.code && a.primary.start() == b.primary.start() && a.message == b.message
    });
    out
}

/// The outcome of a native build.
#[derive(Debug, Clone)]
pub struct BuildOutcome {
    /// The produced executable, if the build succeeded.
    pub artifact: Option<Utf8PathBuf>,
    /// Diagnostics produced (compile errors, or a link failure).
    pub diagnostics: Vec<Diagnostic>,
    /// Whether the build produced an artifact.
    pub ok: bool,
}

/// The JSON envelope for `fai build`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildOutput {
    /// Output schema version.
    pub schema_version: u32,
    /// The produced executable's path, if any.
    pub artifact: Option<String>,
    /// The build's diagnostics, in wire form.
    pub diagnostics: Vec<DiagnosticWire>,
    /// Whether the build succeeded.
    pub ok: bool,
}

impl BuildOutcome {
    /// Builds the JSON wire envelope.
    #[must_use]
    pub fn to_output(&self, resolver: &dyn SpanResolver) -> BuildOutput {
        BuildOutput {
            schema_version: SCHEMA_VERSION,
            artifact: self.artifact.as_ref().map(ToString::to_string),
            diagnostics: to_wire(&self.diagnostics, resolver),
            ok: self.ok,
        }
    }

    /// Renders the outcome for humans (diagnostics, then the artifact path).
    #[must_use]
    pub fn render_human(&self, resolver: &dyn SpanResolver, color: bool) -> String {
        use std::fmt::Write as _;
        let mut out = render_human(&self.diagnostics, resolver, color);
        if let Some(artifact) = &self.artifact {
            let _ = writeln!(out, "built {artifact}");
        }
        out
    }
}

/// Builds (or loads from the content-addressed cache) the relocatable object for
/// each reachable definition, **in parallel across definitions** — each is an
/// independent code generation plus cache lookup. Order is preserved, so the
/// linker input (and the resulting artifact) stays deterministic. Each rayon
/// worker takes its own database handle (a cheap clone sharing the storage and
/// memoization; salsa coordinates concurrent query execution).
fn build_objects(db: &dyn Db, reachable: &[DefId], concurrent: bool) -> Vec<(String, Vec<u8>)> {
    // Run on the large-stack compile pool: a single definition's code generation
    // recurses on its IR depth, which a default worker stack cannot absorb for a
    // deeply nested expression.
    let seed = db.clone_box();
    compile_pool()
        .install(move || {
            reachable
                .par_iter()
                .map_with(seed, |dbh, def| {
                    let db: &dyn Db = &**dbh;
                    let def_file = db.source_file(def.file)?;
                    let bytes =
                        crate::cache::load_or_build_object(db, def_file, def.name, concurrent);
                    Some((symbol_base(db, *def), (*bytes).clone()))
                })
                .collect::<Vec<Option<(String, Vec<u8>)>>>()
        })
        .into_iter()
        .flatten()
        .collect()
}

/// Compiles the closure reachable from `file`'s `main` to a native executable at
/// `out`, reusing cached `object_code` for unchanged definitions. Links no
/// user native dependencies (see [`build_native_with_deps`]).
#[must_use]
pub fn build_native(db: &dyn Db, file: SourceFile, out: &Utf8Path) -> BuildOutcome {
    build_native_with_deps(db, file, out, &crate::manifest::NativeDeps::default())
}

/// Validates exported library code and warms source-package backend artifacts.
pub fn build_library(db: &dyn Db, files: &[SourceFile]) -> crate::CommandResult {
    let mut result = crate::check(db, files);
    if !result.ok {
        return result;
    }
    let roots: Vec<_> = files
        .iter()
        .flat_map(|&file| {
            module_defs(db, file)
                .defs
                .iter()
                .filter(|definition| definition.visibility.is_exported())
                .map(|definition| DefId::new(file.source(db), definition.name))
                .collect::<Vec<_>>()
        })
        .collect();
    let reachable = reachable_from_roots(db, &roots, &FxHashSet::default());
    result.diagnostics.extend(precompile_diagnostics(db, &reachable));
    result.ok = !result
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == fai_diagnostics::Severity::Error);
    if result.ok {
        for definition in reachable {
            if let Some(file) = db.source_file(definition.file) {
                let _ = object_code(db, file, definition.name, true);
            }
        }
    }
    result
}

/// Compiles the closure reachable from `file`'s `main` to a native executable at
/// `out`, linking the project's declared native dependencies (`fai.toml`) so a
/// user `foreign` function's symbol resolves.
#[must_use]
pub fn build_native_with_deps(
    db: &dyn Db,
    file: SourceFile,
    out: &Utf8Path,
    native: &crate::manifest::NativeDeps,
) -> BuildOutcome {
    if !has_main(db, file) {
        return BuildOutcome { artifact: None, diagnostics: vec![no_entry_point()], ok: false };
    }
    let mut reachable = reachable_defs(db, file);
    let mut diagnostics = precompile_diagnostics(db, &reachable);
    if diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return BuildOutcome { artifact: None, diagnostics, ok: false };
    }
    let launch = match crate::entry::prepare(db, file) {
        Ok(launch) => launch,
        Err(error) => {
            diagnostics.push(*error);
            return BuildOutcome { artifact: None, diagnostics, ok: false };
        }
    };
    let concurrent = launch.concurrent;
    let projected = crate::entry::projected_default(db, file, &launch);
    if let Some((adapter, _)) = &projected {
        // A field initializer may have been inlined out of the ordinary runtime
        // builder. The projected entry references that real definition again.
        let mut seen: FxHashSet<_> = reachable.iter().copied().collect();
        let generated: FxHashSet<_> = fai_core::fuse_def(db, file, launch.entry.name)
            .loops
            .iter()
            .map(|function| function.lowered.def)
            .collect();
        let extra: Vec<_> = reachable_from_roots(db, &adapter.referenced_globals(), &generated)
            .into_iter()
            .filter(|def| seen.insert(*def))
            .collect();
        diagnostics.extend(precompile_diagnostics(db, &extra));
        if diagnostics.iter().any(|d| d.severity == Severity::Error) {
            return BuildOutcome { artifact: None, diagnostics, ok: false };
        }
        reachable.extend(extra);
    }

    // Flatten mutual-recursion groups: members compile to wrappers, plus one
    // combined loop per group (built here, like the `fai_main` trampoline, so the
    // cached `object_code` path stays untouched for ordinary definitions).
    let groups = program_groups(db, &reachable);
    // Synthesized deforestation loops (one per fused pipeline), emitted here like
    // the combined loops so the cached `object_code` path stays untouched.
    let fusion = program_fusion(db, &reachable);
    let normal: Vec<DefId> = reachable.iter().copied().filter(|d| !groups.is_member(*d)).collect();
    let mut objects = build_objects(db, &normal, concurrent);
    let namer = |d: DefId| symbol_base(db, d);
    let arity = |d: DefId| {
        (groups.arity.get(&d))
            .or_else(|| fusion.arity.get(&d))
            .copied()
            .unwrap_or_else(|| arity_of(db, d))
    };
    // A member's wrapper presents the member's ABI; the synthetic combined loop is
    // schemeless but **direct-called** by member wrappers (register ABI, all-boxed
    // slots); a fusion loop reports its own raw-scalar register ABI.
    let abi = |d: DefId| {
        if let Some(&n) = groups.arity.get(&d) {
            FnAbi::register_uniform(n)
        } else if let Some(a) = fusion.abi.get(&d) {
            a.clone()
        } else {
            abi_of(db, d)
        }
    };
    // A synthetic combined or fusion loop has no source binding, so it borrows
    // nothing; every other callee reports its real borrow signature.
    let borrows = |d: DefId| {
        if groups.arity.contains_key(&d) || fusion.arity.contains_key(&d) {
            Vec::new()
        } else {
            borrows_of(db, d)
        }
    };
    // Wrappers and combined loops use synthetic parameter layouts, so retain
    // only their intra-procedural facts. Fusion loops participate directly in the
    // owning file's caller graph and keep its inferred entry/result facts.
    let synth_bce = fai_codegen::Bce::synthetic(concurrent);
    for (member, wrapper) in &groups.wrappers {
        objects.push((
            symbol_base(db, *member),
            object_for_def(wrapper, &namer, &arity, &abi, &borrows, &synth_bce),
        ));
    }
    for combined in &groups.combined {
        objects.push((
            symbol_base(db, combined.def),
            object_for_def(combined, &namer, &arity, &abi, &borrows, &synth_bce),
        ));
    }
    let fused_entry = |d: DefId| bounds_entry_of(db, d);
    let fused_result = |d: DefId| bounds_result_of(db, d);
    let fused_bce = fai_codegen::Bce {
        entry_of: &fused_entry,
        result_of: &fused_result,
        shadow: false,
        concurrent,
    };
    for fused in &fusion.loops {
        objects.push((
            symbol_base(db, fused.def),
            object_for_def(fused, &namer, &arity, &abi, &borrows, &fused_bce),
        ));
    }
    // Link a token-taking specialized entry for each definition a reachable caller
    // forwards reuse tokens to (a separate cache unit from the primary object).
    for target in forward_targets(db, &reachable) {
        if let Some(tf) = db.source_file(target.file) {
            objects.push((
                fai_codegen::reuse_symbol(&namer, target),
                (*reuse_object_code(db, tf, target.name, concurrent)).clone(),
            ));
        }
    }

    let (entry, runtime) = if let Some((adapter, runtime)) = &projected {
        for lowered in [adapter, runtime] {
            objects.push((
                symbol_base(db, lowered.def),
                object_for_def(&rc_owned(db, lowered), &namer, &arity, &abi, &borrows, &synth_bce),
            ));
        }
        (adapter.def, runtime.def)
    } else {
        if let Some(adapter) = &launch.adapter {
            objects.push((
                symbol_base(db, adapter.def),
                object_for_def(&rc_owned(db, adapter), &namer, &arity, &abi, &borrows, &synth_bce),
            ));
        }
        (launch.entry, launch.runtime)
    };
    objects.push(("fai_main".to_owned(), main_object(entry, runtime, &namer, concurrent)));

    match link(&objects, out, native) {
        Ok(artifact) => BuildOutcome { artifact: Some(artifact), diagnostics, ok: true },
        Err(message) => {
            let mut diagnostics = diagnostics;
            diagnostics.push(Diagnostic::error(LINK_FAILED, message, tooling_span()));
            BuildOutcome { artifact: None, diagnostics, ok: false }
        }
    }
}

/// The outcome of a JIT run.
#[derive(Debug, Clone)]
pub struct RunOutcome {
    /// The program's exit code (or 4 if it failed to compile).
    pub exit_code: i32,
    /// Compile diagnostics, if any.
    pub diagnostics: Vec<Diagnostic>,
}

impl RunOutcome {
    /// Renders any compile diagnostics for humans.
    #[must_use]
    pub fn render_human(&self, resolver: &dyn SpanResolver, color: bool) -> String {
        render_human(&self.diagnostics, resolver, color)
    }
}

/// Exit code for a program that failed to compile.
const COMPILE_ERROR_EXIT: i32 = 4;

/// Compiles the closure reachable from `file`'s `main` and runs it in process,
/// returning its exit code. Used by the isolated `fai run` worker.
#[must_use]
pub fn jit_run_program(db: &dyn Db, file: SourceFile) -> RunOutcome {
    if !has_main(db, file) {
        return RunOutcome { exit_code: COMPILE_ERROR_EXIT, diagnostics: vec![no_entry_point()] };
    }
    let reachable = reachable_defs(db, file);
    let mut diagnostics = precompile_diagnostics(db, &reachable);
    if diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return RunOutcome { exit_code: COMPILE_ERROR_EXIT, diagnostics };
    }
    let launch = match crate::entry::prepare(db, file) {
        Ok(launch) => launch,
        Err(error) => {
            diagnostics.push(*error);
            return RunOutcome { exit_code: COMPILE_ERROR_EXIT, diagnostics };
        }
    };

    // Flatten mutual-recursion groups (members → wrappers, plus a combined loop
    // per group); the member set is consulted in the parallel lowering below.
    let groups = program_groups(db, &reachable);
    let fusion = program_fusion(db, &reachable);
    let members: FxHashSet<DefId> = groups.wrappers.keys().copied().collect();

    // Lower + reference-count (emit-ready, with reuse forwarding) each ordinary
    // reachable def in parallel (independent queries); the JIT compile that follows
    // is serial (one shared module).
    let mut defs: Vec<LoweredDef> = {
        // Run on the large-stack compile pool (see `compile_pool`): each
        // definition's lower + reference-count recurses on its IR depth.
        let seed = db.clone_box();
        let reachable: &[DefId] = &reachable;
        compile_pool().install(move || {
            reachable
                .par_iter()
                .map_with(seed, |dbh, def| {
                    if members.contains(def) {
                        return None; // a group member compiles to its wrapper, added below
                    }
                    let db: &dyn Db = &**dbh;
                    db.source_file(def.file).map(|f| (*rc_emit(db, f, def.name)).clone())
                })
                .collect::<Vec<Option<LoweredDef>>>()
        })
    }
    .into_iter()
    .flatten()
    .collect();
    // Keep a token-taking specialized entry only where a reachable caller forwards
    // to it; clearing it elsewhere stops the JIT emitting an unused entry.
    let targets: FxHashSet<DefId> = forward_targets(db, &reachable).into_iter().collect();
    for d in &mut defs {
        if !targets.contains(&d.def) {
            d.reuse_entry = None;
        }
    }
    defs.extend(groups.wrappers.into_values());
    defs.extend(groups.combined);
    defs.extend(fusion.loops.iter().cloned());
    if let Some(adapter) = &launch.adapter {
        defs.push(rc_owned(db, adapter));
    }

    let namer = |d: DefId| symbol_base(db, d);
    let arity = |d: DefId| {
        (groups.arity.get(&d))
            .or_else(|| fusion.arity.get(&d))
            .copied()
            .unwrap_or_else(|| arity_of(db, d))
    };
    // The synthetic combined loop is direct-called by member wrappers (register ABI,
    // all-boxed slots); a fusion loop reports its own raw-scalar register ABI; every
    // other def reports its own ABI.
    let abi = |d: DefId| {
        if let Some(&n) = groups.arity.get(&d) {
            FnAbi::register_uniform(n)
        } else if let Some(a) = fusion.abi.get(&d) {
            a.clone()
        } else {
            abi_of(db, d)
        }
    };
    let borrows = |d: DefId| {
        if groups.arity.contains_key(&d) || fusion.arity.contains_key(&d) {
            Vec::new()
        } else {
            borrows_of(db, d)
        }
    };
    let entry_of = |d: DefId| bounds_entry_of(db, d);
    let result_of = |d: DefId| bounds_result_of(db, d);
    let bce = fai_codegen::Bce {
        entry_of: &entry_of,
        result_of: &result_of,
        shadow: bce_shadow(),
        concurrent: launch.concurrent,
    };
    // The in-process run path is used for pure programs (no user `foreign`), so no
    // native libraries are loaded.
    let exit_code = fai_codegen::jit_run(
        &defs,
        launch.entry,
        launch.runtime,
        &namer,
        &arity,
        &abi,
        &borrows,
        &bce,
        None,
    );
    RunOutcome { exit_code, diagnostics }
}

/// A compiled, finalized JIT image of the closure reachable from a file's `main`,
/// retained so a caller can fetch a top-level function's closure value and apply
/// it directly (through [`fai_runtime::apply`]) instead of only running `main`.
///
/// This drives a specific function in process — for example, to measure a
/// function's execution time apart from the cost of compiling it (compile once
/// via [`jit_compile`], then apply many times). The image is kept alive for as
/// long as the value lives, so the fetched closures stay callable.
pub struct CompiledProgram {
    program: JitProgram,
    /// The mangled backend symbol of every compiled definition (the namer that
    /// [`fai_codegen::JitProgram::closure_value`] needs).
    names: FxHashMap<DefId, String>,
    /// The entry file's own top-level definitions, by name. Restricted to that
    /// file so a bare name (e.g. `run`) is unambiguous against standard-library
    /// definitions reachable in the same image.
    entry_defs: FxHashMap<Symbol, DefId>,
}

impl CompiledProgram {
    /// The static-closure value of the entry file's top-level binding `name`,
    /// ready to apply via [`fai_runtime::apply`]. `None` if the file has no such
    /// binding (or it was unreachable from `main` and so not compiled).
    ///
    /// The returned value is a long-lived (immortal) static closure; applying it
    /// consumes one reference, so a caller that applies it repeatedly should
    /// [`fai_runtime::fai_dup`] it before each application.
    pub fn function(&mut self, name: Symbol) -> Option<i64> {
        let def = *self.entry_defs.get(&name)?;
        let Self { program, names, .. } = self;
        let namer = |d: DefId| names[&d].clone();
        Some(program.closure_value(&namer, def))
    }
}

/// Compiles the closure reachable from `file`'s `main` into a retained JIT image
/// (see [`CompiledProgram`]) without running it. `Err` carries the precompile
/// diagnostics (no `main`, or a reachable definition that failed to compile),
/// mirroring [`jit_run_program`]'s error path.
pub fn jit_compile(db: &dyn Db, file: SourceFile) -> Result<CompiledProgram, Vec<Diagnostic>> {
    if !has_main(db, file) {
        return Err(vec![no_entry_point()]);
    }
    // A `jit_compile` image is *fetchable* by name (see [`CompiledProgram::function`]),
    // so it compiles `main`'s closure plus the file's whole exported API as additional
    // roots — an exported (`public` or `internal`) binding stays a standalone function
    // even when it is inlined into (and so dead-code-eliminated from) `main`'s own
    // closure. The entry file is one origin, so an `internal` binding is as fetchable
    // as a `public` one there. The minimal AOT path ([`build_native`]) keeps the
    // tighter main-only reachability.
    let source = file.source(db);
    let mut roots = vec![DefId::new(source, Symbol::intern(ENTRY))];
    if let Some(runtime) = runtime_root(db, file) {
        roots.push(runtime);
    }
    let mut exported: Vec<DefId> = module_defs(db, file)
        .defs
        .iter()
        .filter(|d| d.visibility.is_exported())
        .map(|d| DefId::new(source, d.name))
        .collect();
    exported.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
    roots.extend(exported);
    let reachable = reachable_from_roots(db, &roots, &FxHashSet::default());
    let mut diagnostics = precompile_diagnostics(db, &reachable);
    if diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(diagnostics);
    }
    let launch = match crate::entry::prepare(db, file) {
        Ok(launch) => launch,
        Err(error) => {
            diagnostics.push(*error);
            return Err(diagnostics);
        }
    };

    // Lower + reference-count (emit-ready, with reuse forwarding) each reachable
    // def in parallel (independent queries), as the JIT runner does, then build one
    // finalized image.
    let mut defs: Vec<LoweredDef> = {
        // Run on the large-stack compile pool (see `compile_pool`): each
        // definition's lower + reference-count recurses on its IR depth.
        let seed = db.clone_box();
        let reachable: &[DefId] = &reachable;
        compile_pool().install(move || {
            reachable
                .par_iter()
                .map_with(seed, |dbh, def| {
                    let db: &dyn Db = &**dbh;
                    db.source_file(def.file).map(|f| (*rc_emit(db, f, def.name)).clone())
                })
                .collect::<Vec<Option<LoweredDef>>>()
        })
    }
    .into_iter()
    .flatten()
    .collect();
    let targets: FxHashSet<DefId> = forward_targets(db, &reachable).into_iter().collect();
    for d in &mut defs {
        if !targets.contains(&d.def) {
            d.reuse_entry = None;
        }
    }
    // The reachable bodies (via `rc_emit` → fusion) call synthesized loops, so the
    // loops must be compiled into the same image.
    let fusion = program_fusion(db, &reachable);
    defs.extend(fusion.loops.iter().cloned());

    let mut names: FxHashMap<DefId, String> =
        reachable.iter().map(|&d| (d, symbol_base(db, d))).collect();
    let mut arities: FxHashMap<DefId, usize> =
        reachable.iter().map(|&d| (d, arity_of(db, d))).collect();
    for fused in &fusion.loops {
        names.insert(fused.def, symbol_base(db, fused.def));
        arities.insert(fused.def, fusion.arity.get(&fused.def).copied().unwrap_or(0));
    }
    let entry_defs: FxHashMap<Symbol, DefId> =
        reachable.iter().filter(|d| d.file == source).map(|&d| (d.name, d)).collect();

    let namer = |d: DefId| names[&d].clone();
    let arity = |d: DefId| arities[&d];
    let abi = |d: DefId| fusion.abi.get(&d).cloned().unwrap_or_else(|| abi_of(db, d));
    let borrows =
        |d: DefId| if fusion.arity.contains_key(&d) { Vec::new() } else { borrows_of(db, d) };
    let entry_of = |d: DefId| bounds_entry_of(db, d);
    let result_of = |d: DefId| bounds_result_of(db, d);
    let bce = fai_codegen::Bce {
        entry_of: &entry_of,
        result_of: &result_of,
        shadow: false,
        concurrent: launch.concurrent,
    };
    let program = JitProgram::compile(&defs, &namer, &arity, &abi, &borrows, &bce);
    Ok(CompiledProgram { program, names, entry_defs })
}

fn no_entry_point() -> Diagnostic {
    Diagnostic::error(
        NO_ENTRY_POINT,
        format!("no entry point: define `public {ENTRY} : Runtime -> Unit`"),
        tooling_span(),
    )
}

/// The outcome of building a run bundle: the portable program (if it compiled
/// cleanly) and any diagnostics that must be reported first.
#[derive(Debug, Clone)]
pub struct RunBundleResult {
    /// The serializable program, or `None` if there is no `main` or a reachable
    /// definition failed to compile.
    pub bundle: Option<WireBundle>,
    /// Diagnostics produced while preparing the bundle.
    pub diagnostics: Vec<Diagnostic>,
}

/// Builds a portable [`WireBundle`] for the closure reachable from `file`'s
/// `main`, ready to ship to an isolated worker. The front end runs here (warm in
/// the daemon); the worker only reconstructs and JITs. Carries no native
/// libraries (see [`build_run_bundle_with_deps`]).
#[must_use]
pub fn build_run_bundle(db: &dyn Db, file: SourceFile) -> RunBundleResult {
    build_run_bundle_with_deps(db, file, &crate::manifest::NativeDeps::default())
}

/// Builds a portable [`WireBundle`], recording the project's native shared
/// libraries (`fai.toml`) so the worker can load them before running a program
/// that calls user `foreign` functions.
#[must_use]
pub fn build_run_bundle_with_deps(
    db: &dyn Db,
    file: SourceFile,
    native: &crate::manifest::NativeDeps,
) -> RunBundleResult {
    if !has_main(db, file) {
        return RunBundleResult { bundle: None, diagnostics: vec![no_entry_point()] };
    }
    let reachable = reachable_defs(db, file);
    let mut diagnostics = precompile_diagnostics(db, &reachable);
    if diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return RunBundleResult { bundle: None, diagnostics };
    }
    let launch = match crate::entry::prepare(db, file) {
        Ok(launch) => launch,
        Err(error) => {
            diagnostics.push(*error);
            return RunBundleResult { bundle: None, diagnostics };
        }
    };

    // Flatten mutual-recursion groups (members → wrappers, plus a combined loop
    // per group), so the shipped bundle carries the flattened program.
    let groups = program_groups(db, &reachable);
    let members: FxHashSet<DefId> = groups.wrappers.keys().copied().collect();

    // Definitions a reachable caller forwards reuse tokens to: only these ship
    // their token-taking specialized entry (and its slot classes), so the worker
    // emits a reuse entry exactly where it is used.
    let targets: FxHashSet<DefId> = forward_targets(db, &reachable).into_iter().collect();

    // Lower + reference-count (emit-ready) + serialize each ordinary reachable def
    // in parallel (independent queries), preserving order so the bundle is
    // deterministic.
    let mut defs: Vec<WireDef> = {
        // Run on the large-stack compile pool (see `compile_pool`): each
        // definition's lower + reference-count + serialize recurses on its IR depth.
        let seed = db.clone_box();
        let reachable: &[DefId] = &reachable;
        let members = &members;
        let targets = &targets;
        compile_pool().install(move || {
            reachable
                .par_iter()
                .map_with(seed, |dbh, d| {
                    if members.contains(d) {
                        return None; // a group member ships as its wrapper, added below
                    }
                    let db: &dyn Db = &**dbh;
                    let def_file = db.source_file(d.file)?;
                    let module_of = |x: DefId| module_label(db, x);
                    let lowered = rc_emit(db, def_file, d.name);
                    // Ship the specialized entry and its slot classes only for a
                    // forward target; otherwise drop it so the worker emits no unused
                    // entry.
                    let (lowered, reuse_sig) = if targets.contains(d) {
                        (lowered, reuse_signature(db, def_file, d.name).classes().to_vec())
                    } else if lowered.reuse_entry.is_some() {
                        let mut owned = (*lowered).clone();
                        owned.reuse_entry = None;
                        (Arc::new(owned), Vec::new())
                    } else {
                        (lowered, Vec::new())
                    };
                    Some(def_to_wire(
                        &lowered,
                        &module_of,
                        arity_of(db, *d),
                        abi_of(db, *d),
                        reuse_sig,
                        (*entry_bounds(db, def_file, d.name)).clone(),
                        (*result_facts(db, def_file, d.name)).clone(),
                    ))
                })
                .collect::<Vec<Option<WireDef>>>()
        })
    }
    .into_iter()
    .flatten()
    .collect();
    let module_of = |x: DefId| module_label(db, x);
    for (member, wrapper) in &groups.wrappers {
        // The wrapper is emitted at the member's symbol, so it presents the
        // member's native ABI to direct callers.
        defs.push(def_to_wire(
            wrapper,
            &module_of,
            arity_of(db, *member),
            abi_of(db, *member),
            Vec::new(),
            fai_core::BoundSig::default(),
            fai_core::ResultSig::default(),
        ));
    }
    for combined in &groups.combined {
        // The synthetic combined loop shares padded positional slots across members
        // (the uniform boxed representation), but it is **direct-called** by the
        // member wrappers, so it takes the register ABI with all-boxed slots.
        let arity = groups.arity.get(&combined.def).copied().unwrap_or(0);
        defs.push(def_to_wire(
            combined,
            &module_of,
            arity,
            FnAbi::register_uniform(arity),
            Vec::new(),
            fai_core::BoundSig::default(),
            fai_core::ResultSig::default(),
        ));
    }
    // The synthesized deforestation loops the reachable bodies call: shipped with
    // their own raw-scalar register ABI so the worker marshals direct calls into
    // them identically.
    let fusion = program_fusion(db, &reachable);
    for fused in &fusion.loops {
        let arity = fusion.arity.get(&fused.def).copied().unwrap_or(0);
        let abi = fusion.abi.get(&fused.def).cloned().unwrap_or_default();
        defs.push(def_to_wire(
            fused,
            &module_of,
            arity,
            abi,
            Vec::new(),
            bounds_entry_of(db, fused.def),
            bounds_result_of(db, fused.def),
        ));
    }

    if let Some(adapter) = &launch.adapter {
        defs.push(def_to_wire(
            &rc_owned(db, adapter),
            &module_of,
            1,
            FnAbi::default(),
            Vec::new(),
            fai_core::BoundSig::default(),
            fai_core::ResultSig::default(),
        ));
    }
    let bundle = WireBundle {
        entry: WireDefId {
            module: module_label(db, launch.entry),
            name: launch.entry.name.as_str().to_owned(),
        },
        runtime: WireDefId {
            module: module_label(db, launch.runtime),
            name: launch.runtime.name.as_str().to_owned(),
        },
        defs,
        // The native shared libraries the worker loads before running, so a user
        // `foreign` symbol resolves in the JIT.
        libraries: native.dynamic_library_paths(),
        concurrent: launch.concurrent,
    };
    RunBundleResult { bundle: Some(bundle), diagnostics }
}

/// Loads the bundle's native shared libraries and returns a symbol resolver for
/// the JIT (the user `foreign` symbols), or `None` when there are none. The
/// returned closure owns the library handles, so they stay loaded as long as the
/// JIT image that may call into them. A library that cannot be loaded is an error.
#[allow(unsafe_code)]
pub(crate) fn load_foreign_libraries(
    paths: &[String],
) -> Result<Option<fai_codegen::ForeignLookup>, String> {
    if paths.is_empty() {
        return Ok(None);
    }
    let mut libs: Vec<libloading::Library> = Vec::with_capacity(paths.len());
    for path in paths {
        // SAFETY: loading a user-declared native library by path; its initializers
        // run, as for any `dlopen`. The handle is kept alive by the closure below.
        let lib = unsafe { libloading::Library::new(path) }
            .map_err(|e| format!("could not load native library `{path}`: {e}"))?;
        libs.push(lib);
    }
    let lookup: fai_codegen::ForeignLookup = Box::new(move |name: &str| {
        let mut symbol = name.as_bytes().to_vec();
        symbol.push(0); // NUL-terminate for `dlsym`
        for lib in &libs {
            // SAFETY: resolving a symbol by name in a loaded library; the returned
            // pointer is to that library's code/data, valid while `libs` is alive
            // (this closure owns it).
            if let Ok(sym) = unsafe { lib.get::<*const u8>(&symbol) } {
                return Some(*sym);
            }
        }
        None
    });
    Ok(Some(lookup))
}

/// Deserializes a [`WireBundle`] from the JSON bytes the parent wrote, with
/// serde_json's recursion-depth guard disabled.
///
/// The bundle is the compiler's own output (trusted, not untrusted input), so the
/// guard — which exists only to bound the stack on hostile input — serves no purpose
/// here, and a large program can legitimately exceed it: helper inlining folds many
/// small functions into one caller, so a program that composes several combinators
/// (e.g. the `Async` concurrency helpers) nests the lowered expression deeper than
/// serde_json's default limit. Serialization has no such limit, so the bundle
/// round-trips only with this disabled.
pub fn bundle_from_slice(bytes: &[u8]) -> Result<WireBundle, serde_json::Error> {
    let mut de = serde_json::Deserializer::from_slice(bytes);
    de.disable_recursion_limit();
    let bundle = WireBundle::deserialize(&mut de)?;
    de.end()?;
    Ok(bundle)
}

/// Deserializes a [`TestWireBundle`] from JSON bytes, with the recursion-depth guard
/// disabled (see [`bundle_from_slice`] for why).
pub fn test_bundle_from_slice(bytes: &[u8]) -> Result<TestWireBundle, serde_json::Error> {
    let mut de = serde_json::Deserializer::from_slice(bytes);
    de.disable_recursion_limit();
    let bundle = TestWireBundle::deserialize(&mut de)?;
    de.end()?;
    Ok(bundle)
}

/// JIT-runs a worker bundle with application arguments distinct from the worker's
/// own command line. The arguments are visible to every task through `Env.args`.
#[must_use]
pub fn jit_run_bundle_with_args(bundle: &WireBundle, args: &[String]) -> i32 {
    fai_runtime::with_program_args(args, || jit_run_bundle(bundle))
}

/// Reconstructs a [`WireBundle`] and JIT-runs its entry, returning the exit code.
/// Runs in the (database-free) worker process; applies any requested resource
/// limits first, then loads any declared native libraries so a user `foreign`
/// symbol resolves.
#[must_use]
pub fn jit_run_bundle(bundle: &WireBundle) -> i32 {
    apply_run_limits();
    let foreign_lookup = match load_foreign_libraries(&bundle.libraries) {
        Ok(lookup) => lookup,
        Err(message) => {
            eprintln!("fai: {message}");
            return 1;
        }
    };
    let rebuilt = from_wire(bundle);
    let labels = rebuilt.module_labels;
    let arities = rebuilt.arities;
    let abis = rebuilt.abis;
    // The bundle carries each definition's borrow flags (its `entry_borrowed`); a
    // direct caller reads them to release boxed scalar arguments lent to a borrowed
    // parameter.
    let borrows: FxHashMap<DefId, Vec<bool>> =
        rebuilt.defs.iter().map(|d| (d.def, d.entry_borrowed.clone())).collect();
    let namer = |d: DefId| mangle(labels.get(&d.file).map_or("M", String::as_str), d.name.as_str());
    let arity = |d: DefId| arities.get(&d).copied().unwrap_or(0);
    let abi = |d: DefId| abis.get(&d).cloned().unwrap_or_default();
    let borrow = |d: DefId| borrows.get(&d).cloned().unwrap_or_default();
    // The bundle carries each definition's inferred bounds facts (computed in the
    // database-holding process), so the worker elides the same checks without the
    // query database.
    let entry_of = |d: DefId| rebuilt.bounds_entry.get(&d).cloned().unwrap_or_default();
    let result_of = |d: DefId| rebuilt.bounds_result.get(&d).cloned().unwrap_or_default();
    let bce = fai_codegen::Bce {
        entry_of: &entry_of,
        result_of: &result_of,
        shadow: false,
        concurrent: bundle.concurrent,
    };
    fai_codegen::jit_run(
        &rebuilt.defs,
        rebuilt.entry,
        rebuilt.runtime,
        &namer,
        &arity,
        &abi,
        &borrow,
        &bce,
        foreign_lookup,
    )
}

/// Applies self-imposed resource limits from the environment (set by the daemon
/// when supervising a run or test). A CPU-time limit (`FAI_RUN_CPU_SECS`,
/// seconds) is the default guard; a memory cap (`FAI_RUN_AS_BYTES`, bytes) is
/// opt-in. Enforced via `setrlimit` on Unix and a Job Object on Windows; a no-op
/// on other targets.
#[cfg(unix)]
pub(crate) fn apply_run_limits() {
    use nix::sys::resource::{Resource, setrlimit};
    if let Ok(secs) = std::env::var("FAI_RUN_CPU_SECS").map(|v| v.parse::<u64>())
        && let Ok(secs) = secs
    {
        let _ = setrlimit(Resource::RLIMIT_CPU, secs, secs);
    }
    if let Ok(bytes) = std::env::var("FAI_RUN_AS_BYTES").map(|v| v.parse::<u64>())
        && let Ok(bytes) = bytes
    {
        let _ = setrlimit(Resource::RLIMIT_AS, bytes, bytes);
    }
}

/// Assigns the current process to a new Job Object carrying the requested limits
/// — a per-process committed-memory cap (`FAI_RUN_AS_BYTES`) and/or a user-mode
/// CPU-time limit (`FAI_RUN_CPU_SECS`) — which the OS enforces by terminating the
/// process when either is exceeded (the peer of the Unix `setrlimit` path). The
/// job handle is intentionally left open: the assigned process keeps the job and
/// its limits alive, and the OS reclaims both on exit. Best-effort throughout — a
/// failure (e.g. an environment that forbids job nesting) just leaves the worker
/// unbounded by the job, exactly as a failed `setrlimit` would.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn apply_run_limits() {
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
        JOB_OBJECT_LIMIT_PROCESS_TIME, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let cpu_secs = std::env::var("FAI_RUN_CPU_SECS").ok().and_then(|v| v.parse::<u64>().ok());
    let mem_bytes = std::env::var("FAI_RUN_AS_BYTES").ok().and_then(|v| v.parse::<u64>().ok());
    if cpu_secs.is_none() && mem_bytes.is_none() {
        return;
    }

    // SAFETY: a null attribute pointer and null name request a new, unnamed job
    // object; the call returns null on failure, which we treat as "no limits".
    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        return;
    }

    // SAFETY: the struct is plain-old-data (integers and nested integer structs),
    // so an all-zero value is a valid, limit-free starting point.
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    let mut flags = 0u32;
    if let Some(secs) = cpu_secs {
        // PerProcessUserTimeLimit counts user-mode time in 100-nanosecond ticks.
        info.BasicLimitInformation.PerProcessUserTimeLimit = secs.saturating_mul(10_000_000) as i64;
        flags |= JOB_OBJECT_LIMIT_PROCESS_TIME;
    }
    if let Some(bytes) = mem_bytes {
        info.ProcessMemoryLimit = bytes as usize;
        flags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
    }
    info.BasicLimitInformation.LimitFlags = flags;

    // SAFETY: `info` is fully initialized; we pass its address and exact byte
    // length for the matching extended-limit information class.
    let set = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if set == 0 {
        return;
    }

    // SAFETY: GetCurrentProcess yields a pseudo-handle to this process; assigning
    // it to the configured job binds the limits to us.
    unsafe {
        AssignProcessToJobObject(job, GetCurrentProcess());
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn apply_run_limits() {}

/// Writes the objects and the runtime archive to a temporary directory and links
/// them into a native executable, returning the path actually produced (which
/// gains a `.exe` suffix on Windows). Uses the host's system linker — `cc` on
/// Unix, MSVC `link.exe` on Windows — with the runtime's required system
/// libraries (captured by `build.rs`). The staging directory is removed after
/// linking, including on object-write or linker errors.
fn link(
    objects: &[(String, Vec<u8>)],
    out: &Utf8Path,
    native: &crate::manifest::NativeDeps,
) -> Result<Utf8PathBuf, String> {
    let staging = tempfile::Builder::new()
        .prefix("fai-build-")
        .tempdir()
        .map_err(|e| format!("creating build directory: {e}"))?;
    let dir = staging.path();

    // MSVC's `link.exe` wants object inputs named `.obj`; Unix linkers accept any
    // extension. The bytes are host-native objects from Cranelift either way.
    let obj_ext = if cfg!(target_env = "msvc") { "obj" } else { "o" };
    let mut object_paths = Vec::with_capacity(objects.len());
    for (name, bytes) in objects {
        let path = dir.join(format!("{name}.{obj_ext}"));
        std::fs::write(&path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
        object_paths.push(path);
    }
    let archive_name =
        if cfg!(target_env = "msvc") { "fai_runtime.lib" } else { "libfai_runtime.a" };
    let archive = dir.join(archive_name);
    std::fs::write(&archive, RUNTIME_ARCHIVE)
        .map_err(|e| format!("writing runtime archive: {e}"))?;
    for (name, bytes) in RUNTIME_LIBRARIES {
        std::fs::write(dir.join(name), bytes)
            .map_err(|e| format!("writing runtime library {name}: {e}"))?;
    }

    // Native executables need the platform's executable extension (`.exe` on
    // Windows, none elsewhere). Respect an extension the caller already gave.
    let exe_ext = std::env::consts::EXE_EXTENSION;
    let target = if !exe_ext.is_empty() && out.extension().is_none() {
        out.with_extension(exe_ext)
    } else {
        out.to_owned()
    };

    // The user's extra object/archive files (from `fai.toml`) link alongside the
    // generated objects so a `foreign` function's symbol resolves.
    for obj in &native.objects {
        object_paths.push(obj.clone());
    }

    let native_libs: Vec<&str> = RUNTIME_NATIVE_LIBS.split_whitespace().collect();
    if cfg!(target_env = "msvc") {
        link_msvc(&object_paths, &archive, &target, &native_libs, native)?;
    } else {
        link_unix(&object_paths, &archive, &target, &native_libs, native)?;
    }
    Ok(target)
}

/// The `-L<dir>` / `-l<name>` linker flags for the project's declared native
/// libraries (Unix `cc` syntax).
fn native_lib_flags(native: &crate::manifest::NativeDeps) -> Vec<String> {
    let mut flags = Vec::new();
    for dir in &native.lib_dirs {
        flags.push(format!("-L{}", dir.display()));
        if !native.frameworks.is_empty() {
            flags.push(format!("-F{}", dir.display()));
        }
    }
    for lib in &native.libs {
        flags.push(format!("-l{lib}"));
    }
    for framework in &native.frameworks {
        flags.push("-framework".to_owned());
        flags.push(framework.clone());
    }
    flags
}

/// Links with a Unix C compiler driver (`$CC`, default `cc`), which supplies the
/// C runtime startup and resolves the runtime's system dependencies.
fn link_unix(
    objects: &[std::path::PathBuf],
    archive: &std::path::Path,
    out: &Utf8Path,
    native_libs: &[&str],
    native: &crate::manifest::NativeDeps,
) -> Result<(), String> {
    let linker = std::env::var("CC").unwrap_or_else(|_| "cc".to_owned());
    let mut command = std::process::Command::new(&linker);
    command.args(objects).arg(archive).arg("-o").arg(out.as_std_path());
    command.arg(if cfg!(target_vendor = "apple") {
        "-Wl,-dead_strip"
    } else {
        "-Wl,--gc-sections"
    });
    // Search directories for the runtime archive's bundled dependency libraries.
    if let Some(dir) = archive.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        command.arg(format!("-L{}", dir.display()));
    }
    // The project's declared `-L`/`-l` native libraries.
    command.args(native_lib_flags(native));
    if native_libs.is_empty() {
        // Fall back to the historic Linux set if the toolchain reported nothing.
        if cfg!(target_os = "linux") {
            command.args(["-lpthread", "-ldl", "-lm"]);
        }
    } else {
        command.args(native_libs);
    }
    run_linker(&mut command)
}

fn run_linker(command: &mut std::process::Command) -> Result<(), String> {
    let linker = command.get_program().to_string_lossy().into_owned();
    let output =
        command.output().map_err(|error| format!("invoking linker `{linker}`: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let mut message = format!("linker `{linker}` exited with {}", output.status);
    for bytes in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(bytes);
        if !text.trim().is_empty() {
            message.push('\n');
            message.push_str(text.trim());
        }
    }
    Err(message)
}

fn select_msvc_linker(
    explicit: Option<std::path::PathBuf>,
    tools: Option<&std::path::Path>,
    host: &str,
    target: &str,
) -> std::path::PathBuf {
    if let Some(explicit) = explicit {
        return explicit;
    }
    if let Some(tools) = tools {
        for host in [host, target, "x64"] {
            let linker =
                tools.join("bin").join(format!("Host{host}")).join(target).join("link.exe");
            if linker.is_file() {
                return linker;
            }
        }
    }
    "link.exe".into()
}

/// Links with the MSVC linker (`link.exe`, overridable via `$FAI_LINKER`). The
/// runtime archive's objects carry `/DEFAULTLIB` directives for the C runtime, so
/// the CRT entry point (`mainCRTStartup`) finds the emitted `main`; the reported
/// Win32 import libraries cover the rest. Requires the MSVC environment (the
/// `LIB` paths) on `PATH`, as a normal Rust toolchain build already does.
fn link_msvc(
    objects: &[std::path::PathBuf],
    archive: &std::path::Path,
    out: &Utf8Path,
    native_libs: &[&str],
    native: &crate::manifest::NativeDeps,
) -> Result<(), String> {
    let target = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        arch => arch,
    };
    let host = std::env::var("VSCMD_ARG_HOST_ARCH").unwrap_or_else(|_| target.into());
    let tools = std::env::var_os("VCToolsInstallDir").map(std::path::PathBuf::from);
    // Developer-shell metadata avoids a same-named Unix utility earlier on a
    // Git Bash PATH. Explicit user selection continues to take precedence.
    let linker = select_msvc_linker(
        std::env::var_os("FAI_LINKER").map(Into::into),
        tools.as_deref(),
        &host,
        target,
    );
    let mut command = std::process::Command::new(&linker);
    command.arg("/NOLOGO").arg("/SUBSYSTEM:CONSOLE").arg("/OPT:REF").arg(format!("/OUT:{out}"));
    // Search directories for the runtime archive's bundled dependency libraries
    // (e.g. `windows-targets`'s `windows.<ver>.lib`).
    if let Some(dir) = archive.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        command.arg(format!("/LIBPATH:{}", dir.display()));
    }
    command.args(objects).arg(archive).args(native_libs);
    // The project's declared native libraries, in MSVC flag syntax.
    for dir in &native.lib_dirs {
        command.arg(format!("/LIBPATH:{}", dir.display()));
    }
    for lib in &native.libs {
        command.arg(format!("{lib}.lib"));
    }
    // Per-definition objects can exceed CreateProcess's command-line limit.
    // Keep the response file beside the archive so the staging owner also removes
    // it on failure. UTF-16 with a BOM preserves Windows paths beyond ASCII.
    let response = archive.with_extension("rsp");
    let bytes = msvc_response_file(command.get_args())?;
    std::fs::write(&response, bytes)
        .map_err(|e| format!("writing linker response file {}: {e}", response.display()))?;
    let mut argument = std::ffi::OsString::from("@");
    argument.push(&response);
    run_linker(std::process::Command::new(&linker).arg(argument))
}

fn msvc_response_file<'a>(
    arguments: impl IntoIterator<Item = &'a std::ffi::OsStr>,
) -> Result<Vec<u8>, String> {
    let mut units = vec![0xfeff];
    for argument in arguments {
        #[cfg(windows)]
        let argument: Vec<u16> = {
            use std::os::windows::ffi::OsStrExt;
            argument.encode_wide().collect()
        };
        #[cfg(not(windows))]
        let argument: Vec<u16> = argument
            .to_str()
            .ok_or("MSVC linker arguments must be representable as UTF-16")?
            .encode_utf16()
            .collect();
        if argument.iter().any(|unit| matches!(unit, 0 | 10 | 13)) {
            return Err("MSVC linker arguments may not contain NUL or a newline".into());
        }
        units.push(34);
        let mut slashes = 0;
        for unit in argument {
            if unit == 92 {
                slashes += 1;
            } else {
                // Windows quoting doubles backslashes before a quote, including
                // the closing quote; literal quotes need one further backslash.
                units.extend(std::iter::repeat_n(
                    92,
                    if unit == 34 { slashes * 2 + 1 } else { slashes },
                ));
                units.push(unit);
                slashes = 0;
            }
        }
        units.extend(std::iter::repeat_n(92, slashes * 2));
        units.extend([34, 10]);
    }
    Ok(units.into_iter().flat_map(u16::to_le_bytes).collect())
}

#[cfg(test)]
mod link_tests {
    use wait_timeout::ChildExt;

    use super::*;

    #[test]
    fn developer_tools_select_the_native_linker_without_a_path_lookup() {
        let directory = tempfile::tempdir().unwrap();
        let linker = directory.path().join("bin/Hostx64/x64/link.exe");
        std::fs::create_dir_all(linker.parent().unwrap()).unwrap();
        std::fs::write(&linker, b"native linker fixture").unwrap();
        assert_eq!(select_msvc_linker(None, Some(directory.path()), "x64", "x64"), linker);
    }

    #[test]
    fn explicit_linker_selection_precedes_developer_tools() {
        let directory = tempfile::tempdir().unwrap();
        let selected = directory.path().join("custom-link.exe");
        assert_eq!(
            select_msvc_linker(Some(selected.clone()), Some(directory.path()), "x64", "x64"),
            selected
        );
    }

    #[test]
    fn absent_developer_tools_retain_the_path_fallback() {
        assert_eq!(
            select_msvc_linker(None, None, "x64", "x64"),
            std::path::PathBuf::from("link.exe")
        );
    }

    #[test]
    fn linker_errors_preserve_both_output_streams() {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "backend::link_tests::link_output_worker", "--nocapture"])
            .env("FAI_LINK_OUTPUT_TEST", "1");
        let error = run_linker(&mut command).unwrap_err();
        assert!(error.contains("stdout linker detail"), "{error}");
        assert!(error.contains("stderr linker detail"), "{error}");
    }

    #[test]
    fn link_output_worker() {
        if std::env::var_os("FAI_LINK_OUTPUT_TEST").is_none() {
            return;
        }
        println!("stdout linker detail");
        eprintln!("stderr linker detail");
        std::process::exit(17);
    }

    fn response_text(arguments: &[&str]) -> String {
        let bytes = msvc_response_file(arguments.iter().map(std::ffi::OsStr::new)).unwrap();
        assert_eq!(&bytes[..2], &[0xff, 0xfe]);
        let words: Vec<_> =
            bytes[2..].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        String::from_utf16(&words).unwrap()
    }

    #[test]
    fn msvc_response_preserves_unicode_paths_and_spaces() {
        assert_eq!(
            response_text(&["/OUT:C:\\build space\\程序😀.exe"]),
            "\"/OUT:C:\\build space\\程序😀.exe\"\n"
        );
    }

    #[test]
    fn msvc_response_escapes_trailing_backslashes() {
        assert_eq!(
            response_text(&["/LIBPATH:C:\\build space\\"]),
            "\"/LIBPATH:C:\\build space\\\\\"\n"
        );
    }

    #[test]
    fn msvc_response_escapes_embedded_quotes() {
        assert_eq!(response_text(&["a\\\"b"]), "\"a\\\\\\\"b\"\n");
    }

    #[test]
    fn msvc_response_keeps_argument_boundaries() {
        assert_eq!(
            response_text(&["", "one.obj", "/OPT:REF"]),
            "\"\"\n\"one.obj\"\n\"/OPT:REF\"\n"
        );
    }

    #[test]
    fn msvc_response_rejects_line_injection() {
        assert!(msvc_response_file([std::ffi::OsStr::new("file.obj\n/OUT:other.exe")]).is_err());
    }

    #[test]
    #[cfg(target_env = "msvc")]
    fn long_msvc_invocation_reaches_the_linker() {
        let directory = tempfile::tempdir().unwrap();
        let archive = directory.path().join("empty.lib");
        std::fs::write(&archive, b"invalid library").unwrap();
        let objects = vec![directory.path().join("object with a long filename.obj"); 2048];
        let out = Utf8Path::new("unused.exe");
        let error = link_msvc(&objects, &archive, out, &[], &Default::default()).unwrap_err();
        assert!(error.contains("exited with"), "the linker must launch: {error}");
    }

    #[track_caller]
    fn assert_staging_cleanup(case: &str) -> tempfile::TempDir {
        let workspace = tempfile::Builder::new().prefix("fai-link-test-").tempdir().unwrap();
        let temporary = workspace.path().join("temporary");
        std::fs::create_dir(&temporary).unwrap();
        let output = workspace.path().join("program");
        let native = workspace.path().join("user.o");
        std::fs::write(&native, b"user-owned input").unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "backend::link_tests::staging_worker", "--nocapture"])
            .env("FAI_LINK_TEST_CASE", case)
            .env("FAI_LINK_TEST_OUTPUT", &output)
            .env("FAI_LINK_TEST_NATIVE", &native)
            .env("TMPDIR", &temporary)
            .env("TEMP", &temporary)
            .env("TMP", &temporary)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let finished = child.wait_timeout(std::time::Duration::from_secs(60)).unwrap().is_some();
        if !finished {
            child.kill().unwrap();
        }
        let result = child.wait_with_output().unwrap();
        assert!(
            finished && result.status.success(),
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        let leftovers: Vec<_> = std::fs::read_dir(&temporary)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with("fai-build-"))
            .collect();
        assert!(leftovers.is_empty(), "staging directories survived: {leftovers:?}");
        assert_eq!(std::fs::read(&native).unwrap(), b"user-owned input");
        workspace
    }

    #[test]
    fn successful_link_removes_staging_and_keeps_the_executable() {
        let workspace = assert_staging_cleanup("success");
        let executable =
            workspace.path().join("program").with_extension(std::env::consts::EXE_EXTENSION);
        let output = std::process::Command::new(executable).output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), "linked\n");
    }

    #[test]
    fn failed_link_removes_staging_and_keeps_user_inputs() {
        assert_staging_cleanup("link-error");
    }

    #[test]
    fn object_write_failure_removes_staging() {
        assert_staging_cleanup("write-error");
    }

    #[test]
    fn staging_worker() {
        let Ok(case) = std::env::var("FAI_LINK_TEST_CASE") else { return };
        let out = Utf8PathBuf::from(std::env::var("FAI_LINK_TEST_OUTPUT").unwrap());
        match case.as_str() {
            "success" => {
                let mut db = fai_db::FaiDatabase::new();
                fai_types::std_lib::load_std(&mut db);
                let id = db.add_source(
                    "Main.fai".into(),
                    "module Main\npublic main : Runtime -> Unit / { Console }\nlet main runtime = runtime.console.writeLine \"linked\"\n".into(),
                );
                let result = build_native(&db, db.source_file(id).unwrap(), &out);
                assert!(result.ok, "{:?}", result.diagnostics);
            }
            "link-error" => {
                let native = crate::manifest::NativeDeps {
                    objects: vec![std::env::var("FAI_LINK_TEST_NATIVE").unwrap().into()],
                    ..Default::default()
                };
                let error = link(&[("broken".into(), vec![0, 1, 2])], &out, &native).unwrap_err();
                assert!(error.contains("linker"), "{error}");
            }
            "write-error" => {
                let error = link(
                    &[("missing/object".into(), Vec::new())],
                    &out,
                    &crate::manifest::NativeDeps::default(),
                )
                .unwrap_err();
                assert!(error.starts_with("writing "), "{error}");
            }
            _ => panic!("unknown link test"),
        }
    }
}
