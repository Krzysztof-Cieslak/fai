//! CLI and daemon request types for read-only compiler workspace queries.
//! The installed Fai compiler resolves targets and renders the result.

use serde::{Deserialize, Serialize};

use crate::Session;

/// A read-only code-intelligence request (CLI.md §8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueryRequest {
    /// List/search symbols (optionally within a module).
    Symbols { module: Option<String>, limit: Option<usize> },
    /// Resolve a target to its definition site(s).
    Def { target: String },
    /// Find all references to a target.
    Refs { target: String, limit: Option<usize> },
    /// The type at a target.
    Type { target: String },
    /// Docs and contracts for a target.
    Docs { target: String },
    /// The outline of a file/module.
    Outline { target: String },
    /// A module's public interface.
    Api { module: String },
    /// Reverse dependencies of a target (transitive closure when `transitive`).
    Dependents { target: String, transitive: bool, limit: Option<usize> },
    /// Inbound call edges (the definitions that reference the target).
    Callers { target: String },
    /// Outbound call edges (the definitions the target references).
    Callees { target: String },
    /// The capability footprint of a function.
    Caps { target: String },
    /// Hoogle-style search by a type pattern.
    Search { pattern: String, limit: Option<usize> },
    /// A command that is recognized but not implemented yet.
    Unsupported { name: String },
}

/// The outcome of a query: its JSON body and whether it succeeded.
#[derive(Debug, Clone)]
pub struct QueryResult {
    /// Pretty-printed JSON body (the stable wire output).
    pub json: String,
    /// A human-readable rendering.
    pub human: String,
    /// Whether the query produced a result (a missing target is `false`).
    pub ok: bool,
}

impl QueryResult {
    pub(crate) fn from_serializable<T: Serialize>(value: &T, ok: bool) -> Self {
        let json = serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_owned());
        // The human rendering is the JSON for now (agents consume JSON); a richer
        // textual form can be added without changing the wire schema.
        QueryResult { human: json.clone(), json, ok }
    }
}

/// Runs a query against `session`.
#[must_use]
pub fn run_query(session: &Session, request: &QueryRequest) -> QueryResult {
    crate::candidate::query(session, request)
}
