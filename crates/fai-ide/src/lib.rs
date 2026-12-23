//! Code-intelligence results shared by `fai query`, the daemon and the LSP.
//! The production host reads these facts from the Fai workspace. Only the
//! historical comparison harness needs the original Rust queries.

mod model;
pub mod repr;
pub use model::*;

#[cfg(feature = "rust-reference")]
pub mod code_action;
#[cfg(feature = "rust-reference")]
pub mod completion;
#[cfg(feature = "rust-reference")]
pub mod highlight;
#[cfg(feature = "rust-reference")]
pub mod query;
#[cfg(feature = "rust-reference")]
pub mod target;

#[cfg(feature = "rust-reference")]
pub use code_action::code_actions_at;
#[cfg(feature = "rust-reference")]
pub use completion::completions_at;
#[cfg(feature = "rust-reference")]
pub use highlight::{inlay_hints, semantic_tokens};
#[cfg(feature = "rust-reference")]
pub use query::{
    api, callees, callers, caps, checked_rename_at, completion_docs, def, definition_at,
    dependents, docs, document_symbols, hover_at, outline, prepare_rename_at, references_at, refs,
    rename_at, search, signature_help_at, symbols, type_at, workspace_symbols,
};
#[cfg(feature = "rust-reference")]
pub use target::{ResolvedTarget, resolve_target};
