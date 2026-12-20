//! Name resolution, the module graph, and visibility for Fai.
//!
//! This crate pairs signatures with bindings, resolves every reference in a body
//! to a local, a definition, or a builtin, builds the module interface
//! (`module_exports`) used by the cross-module firewall, and computes the
//! per-module strongly-connected components that bound inference. It emits
//! diagnostics in the `FAI2xxx` range; every code is catalogued in [`CODES`].
//!
//! Skeleton: the queries land incrementally across M2.

mod ids;
// salsa's `tracked` macro emits `unsafe impl`s; these modules are the only place
// in the crate that carries them (we write no `unsafe` by hand), mirroring
// `fai-db`/`fai-syntax`.
#[allow(unsafe_code)]
mod bodies;
#[allow(unsafe_code)]
mod decls;
pub mod intrinsics;
#[allow(unsafe_code)]
mod module;
#[allow(unsafe_code)]
mod scc;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod visibility_tests;

pub use bodies::{ResolvedBodies, resolve};
pub use decls::{
    CtorInfo, InterfaceDecls, InterfaceInfo, TypeDeclInfo, TypeDecls, interface_decls, type_decls,
};
pub use ids::{AdtRef, CtorRef, DefId, InterfaceRef, LocalId, Res, is_upper, qualify};
pub use module::{
    DefInfo, DuplicateExport, Export, ExportKind, ModuleDefs, ModuleInterface, ModuleName,
    PRELUDE_MODULE, PreludeExports, duplicate_module_files, emit_duplicate_module_errors,
    emit_duplicate_prelude_export_errors, merge_auto_imports, module_defs, module_file,
    module_file_from, module_interface, module_internal_interface, module_name, prelude_exports,
    prelude_module_file, prelude_source, std_files, std_module_file,
};

#[allow(unsafe_code)]
mod imports;
pub use imports::{
    ImportBinding, ImportFailure, ModuleTarget, emit_import_diagnostics, import_bindings,
    module_path_target, module_prefix, module_target, visible_module_bindings,
};
pub use scc::{ModuleSccs, Scc, def_deps, module_sccs, recursive_defs};

use fai_diagnostics::{CodeInfo, DiagnosticCode, Severity};

/// A name could not be resolved to any binding, parameter, or builtin.
pub const UNBOUND_NAME: DiagnosticCode = DiagnosticCode::new("FAI2001");
/// A bare name resolves to more than one definition.
pub const AMBIGUOUS_NAME: DiagnosticCode = DiagnosticCode::new("FAI2002");
/// A qualified reference names a binding that is not `public`.
pub const PRIVATE_REFERENCE: DiagnosticCode = DiagnosticCode::new("FAI2003");
/// Two bindings in one module share a name.
pub const DUPLICATE_DEFINITION: DiagnosticCode = DiagnosticCode::new("FAI2004");
/// A signature has no matching binding.
pub const ORPHAN_SIGNATURE: DiagnosticCode = DiagnosticCode::new("FAI2005");
/// A name has more than one signature.
pub const MULTIPLE_SIGNATURES: DiagnosticCode = DiagnosticCode::new("FAI2006");
/// Two modules declare the same top-level name.
pub const DUPLICATE_MODULE: DiagnosticCode = DiagnosticCode::new("FAI2007");
/// A qualified reference names a module that does not exist.
pub const UNRESOLVED_MODULE: DiagnosticCode = DiagnosticCode::new("FAI2008");
/// A binding carries a visibility marker when a signature already exists.
pub const BINDING_VISIBILITY_MARKER: DiagnosticCode = DiagnosticCode::new("FAI2009");
/// A binding shadows a prelude name (a warning).
pub const SHADOWS_PRELUDE: DiagnosticCode = DiagnosticCode::new("FAI2010");
/// A `forall` repeats a binder name.
pub const DUPLICATE_BINDER: DiagnosticCode = DiagnosticCode::new("FAI2011");
/// An upper-case name is not a known data constructor.
pub const UNBOUND_CONSTRUCTOR: DiagnosticCode = DiagnosticCode::new("FAI2012");
/// More than one auto-imported module exports the same name (a warning).
pub const DUPLICATE_PRELUDE_EXPORT: DiagnosticCode = DiagnosticCode::new("FAI2013");
/// The `Prim` intrinsics module is referenced outside a standard-library module.
pub const INTRINSIC_OUTSIDE_STD: DiagnosticCode = DiagnosticCode::new("FAI2014");
/// An exported signature, alias, constructor field, or interface method exposes
/// a less-visible type/interface/effect name.
pub const PRIVATE_TYPE_IN_PUBLIC_SIGNATURE: DiagnosticCode = DiagnosticCode::new("FAI2015");
/// A nested module's name collides with another module, type, interface, or
/// constructor declared in the same scope.
pub const MODULE_NAME_CONFLICT: DiagnosticCode = DiagnosticCode::new("FAI2016");
/// A qualified path names a module where a value or type is expected (it has no
/// trailing member).
pub const MODULE_AS_VALUE: DiagnosticCode = DiagnosticCode::new("FAI2017");
/// A constructor of an opaque type is referenced from another file.
pub const OPAQUE_CONSTRUCTOR: DiagnosticCode = DiagnosticCode::new("FAI2018");
/// A `foreign` declaration is marked `public` or `internal`.
pub const PUBLIC_FOREIGN: DiagnosticCode = DiagnosticCode::new("FAI2019");
/// An `internal` member is referenced from a different origin (e.g. user code
/// naming a standard-library `internal` binding).
pub const INTERNAL_REFERENCE: DiagnosticCode = DiagnosticCode::new("FAI2020");
/// An import names an unavailable normal/development dependency alias.
pub const UNKNOWN_DEPENDENCY: DiagnosticCode = DiagnosticCode::new("FAI2021");
/// An imported module or public re-export path is unavailable.
pub const INVALID_IMPORT: DiagnosticCode = DiagnosticCode::new("FAI2022");
/// An imported binding conflicts with an existing module/type namespace name.
pub const IMPORT_NAME_CONFLICT: DiagnosticCode = DiagnosticCode::new("FAI2023");
/// Module import/re-export traversal is cyclic or exceeds its depth bound.
pub const CYCLIC_IMPORT: DiagnosticCode = DiagnosticCode::new("FAI2024");
/// An alternative binds a different set of names or binds a name twice.
pub const INCONSISTENT_ALTERNATIVES: DiagnosticCode = DiagnosticCode::new("FAI2025");

/// Diagnostic codes owned by name resolution/visibility (the `FAI2xxx` range).
pub const CODES: &[CodeInfo] = &[
    CodeInfo {
        code: INCONSISTENT_ALTERNATIVES,
        title: "inconsistent or-pattern bindings",
        default_severity: Severity::Error,
        explanation: "Each alternative of an or-pattern must bind the same names exactly once. \
                      Use `_` for ignored fields or give the alternatives separate arms. \
                      For example, `Left x | Right x -> x` binds `x` on both paths.",
    },
    CodeInfo {
        code: UNKNOWN_DEPENDENCY,
        title: "unknown imported dependency",
        default_severity: Severity::Error,
        explanation: "The first component of an import must name a direct dependency declared for the importing package and source scope. Production source cannot import development-only dependencies, and transitive dependencies require a public module re-export or a direct declaration.",
    },
    CodeInfo {
        code: INVALID_IMPORT,
        title: "unavailable imported module",
        default_severity: Severity::Error,
        explanation: "An import or re-export path names a missing, ambiguous, or private module binding. External imports select library modules; executable and test-only sources are not a dependency's public surface. Follow only public re-exports across files.",
    },
    CodeInfo {
        code: IMPORT_NAME_CONFLICT,
        title: "import name conflict",
        default_severity: Severity::Error,
        explanation: "A module import collides with another import, an automatically available module, or a name in the same module/type namespace. Choose a distinct upper-case alias with `as`; import order never selects a winner.",
    },
    CodeInfo {
        code: CYCLIC_IMPORT,
        title: "cyclic module re-export",
        default_severity: Severity::Error,
        explanation: "Module re-exports form a cycle or exceed 128 import layers. Break the cycle or expose a shorter public module path. Resolution reports a diagnostic instead of recursing through an unbounded import chain.",
    },
    CodeInfo {
        code: UNBOUND_NAME,
        title: "unbound name",
        default_severity: Severity::Error,
        explanation: "A name could not be resolved to any local, this module's top level, or the \
                      auto-imported prelude. Check for a typo, a missing binding, or a needed \
                      qualified `Module.name`.",
    },
    CodeInfo {
        code: AMBIGUOUS_NAME,
        title: "ambiguous name",
        default_severity: Severity::Error,
        explanation: "A bare name resolves to more than one definition. Disambiguate it with a \
                      qualified `Module.name`.",
    },
    CodeInfo {
        code: PRIVATE_REFERENCE,
        title: "reference to a private binding",
        default_severity: Severity::Error,
        explanation: "A qualified reference names a member that is not `public` in the target \
                      module, so it is not visible across files. Mark the member `public` (and \
                      give it a signature), or move the caller into the same file.",
    },
    CodeInfo {
        code: DUPLICATE_DEFINITION,
        title: "duplicate definition",
        default_severity: Severity::Error,
        explanation: "Two bindings in the same module scope share a name. Rename or remove one.",
    },
    CodeInfo {
        code: ORPHAN_SIGNATURE,
        title: "signature without a binding",
        default_severity: Severity::Error,
        explanation: "A type signature has no matching `let` binding of the same name. Add the \
                      binding or remove the signature.",
    },
    CodeInfo {
        code: MULTIPLE_SIGNATURES,
        title: "multiple signatures for one name",
        default_severity: Severity::Error,
        explanation: "A name has more than one type signature in the same scope. Keep one.",
    },
    CodeInfo {
        code: DUPLICATE_MODULE,
        title: "duplicate module name",
        default_severity: Severity::Error,
        explanation: "Two visible files declare the same top-level module name. Names must be \
                      unique within the observing package and target scope, including reserved \
                      standard modules. The duplicated name is excluded from that scope's lookup.",
    },
    CodeInfo {
        code: UNRESOLVED_MODULE,
        title: "unresolved module",
        default_severity: Severity::Error,
        explanation: "A qualified path's leading segment names no module — neither a nested \
                      module in scope nor an automatically visible file module. Check the \
                      module name and its package or target ownership.",
    },
    CodeInfo {
        code: BINDING_VISIBILITY_MARKER,
        title: "visibility marker on a binding with a signature",
        default_severity: Severity::Error,
        explanation: "Visibility lives on the signature, so a `let` binding may not carry \
                      `public` or `internal` when a signature already exists. Move the marker to \
                      the signature.",
    },
    CodeInfo {
        code: SHADOWS_PRELUDE,
        title: "binding shadows a prelude name",
        default_severity: Severity::Warning,
        explanation: "A binding reuses a name auto-imported from the prelude, hiding it in this \
                      scope. Rename the binding if the prelude name was intended.",
    },
    CodeInfo {
        code: DUPLICATE_BINDER,
        title: "duplicate forall binder",
        default_severity: Severity::Error,
        explanation: "A `forall` contract lists the same binder name twice. Give each binder a \
                      distinct name.",
    },
    CodeInfo {
        code: UNBOUND_CONSTRUCTOR,
        title: "unbound constructor",
        default_severity: Severity::Error,
        explanation: "An upper-case name in expression or pattern position is not a known data \
                      constructor. Check for a typo or a missing `type` declaration.",
    },
    CodeInfo {
        code: DUPLICATE_PRELUDE_EXPORT,
        title: "duplicate auto-imported export",
        default_severity: Severity::Warning,
        explanation: "More than one auto-imported module exports the same name; auto-imported \
                      modules must export disjoint names. (Contributor-facing: it concerns the \
                      standard library's own modules.)",
    },
    CodeInfo {
        code: INTRINSIC_OUTSIDE_STD,
        title: "intrinsics used outside the standard library",
        default_severity: Severity::Error,
        explanation: "The prelude-private `Prim.*` intrinsics are reachable only from \
                      standard-library modules. Use the public wrapper (e.g. `Int.toString`) \
                      instead.",
    },
    CodeInfo {
        code: PRIVATE_TYPE_IN_PUBLIC_SIGNATURE,
        title: "less-visible type exposed by an exported signature",
        default_severity: Severity::Error,
        explanation: "An exported surface (a signature, alias body, constructor field, or interface \
                      method) names a type, interface, or effect atom of narrower reach than itself. \
                      A `public` surface cannot name a `private` or `internal` declaration, and an \
                      `internal` surface cannot name a `private` one, including inside nested \
                      modules. Widen the declaration's visibility or narrow the surface's. \
                      Opaque representations may retain private implementation types.",
    },
    CodeInfo {
        code: MODULE_NAME_CONFLICT,
        title: "name already declared in this module",
        default_severity: Severity::Error,
        explanation: "A nested module's name collides with another module, type, interface, or \
                      constructor in the same scope (they share the upper-case namespace). \
                      Rename one.",
    },
    CodeInfo {
        code: MODULE_AS_VALUE,
        title: "module name used as a value or type",
        default_severity: Severity::Error,
        explanation: "A qualified path resolved to a module rather than a member. Name a member \
                      of the module (e.g. `Module.value`).",
    },
    CodeInfo {
        code: OPAQUE_CONSTRUCTOR,
        title: "constructor of an opaque type",
        default_severity: Severity::Error,
        explanation: "A constructor of an `opaque` type is referenced from another file. An \
                      opaque type exports its name but not its constructors, so it can only be \
                      built and matched through the functions its module provides. Use those \
                      operations instead of the constructor.",
    },
    CodeInfo {
        code: PUBLIC_FOREIGN,
        title: "foreign declaration cannot be exported",
        default_severity: Severity::Error,
        explanation: "A `foreign` declaration binds a raw native function and is always \
                      module-private; it cannot be marked `public` or `internal`. Expose its \
                      behavior through a capability interface (an instance whose methods call it) \
                      and make that public instead.",
    },
    CodeInfo {
        code: INTERNAL_REFERENCE,
        title: "reference to an internal binding",
        default_severity: Severity::Error,
        explanation: "A qualified reference names an `internal` member of another origin — \
                      `internal` exports a member only to files in the same origin (the standard \
                      library, or a package), not across that boundary. Use the public API \
                      instead, or, for your own code, mark the member `public`.",
    },
];
