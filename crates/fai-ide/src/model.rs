//! Shared query and editor results. These types carry only data needed by clients.

use crate::repr::{Capability, Contract, Doc, Location, SpanJson, SymbolRef, TypeRepr};
use serde::{Deserialize, Serialize};

/// Options shared by list-producing commands.
#[derive(Debug, Clone, Copy, Default)]
pub struct ListOpts {
    /// Maximum number of results (`None` = unbounded).
    pub limit: Option<usize>,
}

/// `fai query symbols`.
#[derive(Debug, Serialize)]
pub struct SymbolsResult {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub symbols: Vec<SymbolRef>,
    pub truncated: bool,
}

/// `fai query def`.
#[derive(Debug, Serialize)]
pub struct DefResult {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<SymbolRef>,
    pub definitions: Vec<Location>,
}

/// `fai query type`.
#[derive(Debug, Serialize)]
pub struct TypeResult {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<SymbolRef>,
    #[serde(rename = "type")]
    pub ty: TypeRepr,
}

/// The hover answer at a byte offset: the innermost typed subexpression's type,
/// labelled with the name it refers to when it is a reference.
#[derive(Debug, Serialize)]
pub struct HoverResult {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    /// The referenced name, when the subexpression is a name reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The subexpression's type.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub ty: Option<TypeRepr>,
    /// The subexpression's span (so an editor can underline what it described).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<SpanJson>,
    /// The `///` doc prose of the referenced definition, when the subexpression
    /// is a reference to one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<Doc>,
    /// The contracts attached to the referenced definition.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub contracts: Vec<Contract>,
}

/// One parameter of a signature, as a half-open `[start, end)` slice of the
/// signature label (so the editor can highlight it).
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ParamInfo {
    /// Start offset into the label.
    pub start: u32,
    /// End offset into the label.
    pub end: u32,
}

/// The signature help at a byte offset: the callee's rendered type, its parameter
/// spans, and which parameter the cursor is currently supplying.
#[derive(Debug, Serialize)]
pub struct SignatureHelp {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    /// The full signature label (`name : T1 -> T2 -> R`, or just the type).
    pub label: String,
    /// The parameter slices of `label`, in order.
    pub parameters: Vec<ParamInfo>,
    /// The 0-based index of the parameter currently being supplied.
    pub active_parameter: u32,
}

/// The renameable symbol under the cursor: the precise range to replace and the
/// current name (the editor's rename placeholder).
#[derive(Debug, Serialize)]
pub struct RenameTarget {
    /// The span of the name occurrence under the cursor.
    pub span: SpanJson,
    /// The current name (placeholder for the rename input).
    pub name: String,
}

/// Why a rename cannot be applied as a semantics-preserving token replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameError {
    /// No editable identifier is selected, or it needs syntax-aware rewriting.
    NotRenameable,
    /// The replacement is not an identifier in the target's namespace.
    InvalidName,
    /// The edited workspace would capture a reference, duplicate a declaration,
    /// or cannot be resolved well enough to establish identity preservation.
    ResolutionChanged,
}

impl std::fmt::Display for RenameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotRenameable => "select a user-defined identifier; operators, record puns, and as-pattern binders cannot be renamed by token replacement",
            Self::InvalidName => "the new name must be a non-keyword identifier in the same value or constructor namespace",
            Self::ResolutionChanged => "rename would change name resolution or duplicate a declaration; all affected references must keep their binding",
        })
    }
}

impl std::error::Error for RenameError {}

/// `fai query refs`.
#[derive(Debug, Serialize)]
pub struct RefsResult {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<SymbolRef>,
    pub references: Vec<Location>,
    pub truncated: bool,
}

/// `fai query dependents`.
#[derive(Debug, Serialize)]
pub struct DependentsResult {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<SymbolRef>,
    pub dependents: Vec<SymbolRef>,
    pub transitive: bool,
    pub truncated: bool,
}

/// One edge of a call hierarchy: a related definition and the sites that realize
/// the edge (CLI.md `callers`/`callees`).
#[derive(Debug, Serialize)]
pub struct CallEdge {
    pub symbol: SymbolRef,
    pub sites: Vec<Location>,
}

/// `fai query callers` / `callees`.
#[derive(Debug, Serialize)]
pub struct CallHierarchyResult {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<SymbolRef>,
    pub edges: Vec<CallEdge>,
}

/// `fai query caps`.
#[derive(Debug, Serialize)]
pub struct CapsResult {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<SymbolRef>,
    pub capabilities: Vec<Capability>,
}

/// One hit of a type search.
#[derive(Debug, Serialize)]
pub struct SearchHit {
    pub symbol: SymbolRef,
    #[serde(rename = "type")]
    pub ty: TypeRepr,
    pub score: f64,
}

/// `fai query search`.
#[derive(Debug, Serialize)]
pub struct SearchResult {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub query: String,
    pub results: Vec<SearchHit>,
    pub truncated: bool,
}

/// `fai query outline` / `api` node.
#[derive(Debug, Serialize)]
pub struct OutlineNode {
    pub symbol: SymbolRef,
    pub children: Vec<OutlineNode>,
}

/// `fai query outline`.
#[derive(Debug, Serialize)]
pub struct OutlineResult {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub outline: Vec<OutlineNode>,
}

/// One export in an `api` result.
#[derive(Debug, Serialize)]
pub struct ApiExport {
    pub symbol: SymbolRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<Doc>,
    pub contracts: Vec<Contract>,
}

/// `fai query api`.
#[derive(Debug, Serialize)]
pub struct ApiResult {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub module: String,
    pub exports: Vec<ApiExport>,
    /// Public module re-exports, retaining the original module's source location.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<ApiModuleExport>,
}

/// A module alias exported through `public import`.
#[derive(Debug, Serialize)]
pub struct ApiModuleExport {
    /// Name visible under the exporting module.
    pub name: String,
    /// Original top-level/nested module path.
    pub target: String,
    /// Location of the original module's file header.
    pub span: SpanJson,
}

/// `fai query docs`.
#[derive(Debug, Serialize)]
pub struct DocsResult {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<SymbolRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<Doc>,
    pub contracts: Vec<Contract>,
}

/// The `///` docs and attached contracts of the definition identified by a
/// completion item's resolve payload (its defining file id + qualified name).
///
/// Keyed by the exact `(file, name)` captured when the completion item was built,
/// so it is unambiguous (no name re-resolution) and works for nested-module
/// members. Powers the LSP `completionItem/resolve` lazy-doc round trip.
#[derive(Debug, Serialize)]
pub struct CompletionDocs {
    /// The definition's `///` doc prose, if any.
    pub doc: Option<Doc>,
    /// The contracts attached to the definition.
    pub contracts: Vec<Contract>,
}

/// The kind of a completion candidate.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CompletionKind {
    /// A function binding (its type is an arrow).
    Function,
    /// A non-function value binding.
    Value,
    /// A data constructor.
    Constructor,
    /// A record field.
    Field,
    /// A module.
    Module,
}

/// A resolvable item's stable identity: the defining file and the definition's
/// qualified name. This identity is carried through
/// the LSP `completionItem/resolve` round trip so the chosen item's `///` docs and
/// contracts can be fetched lazily without a cursor position. `file` is the raw
/// [`fai_span::SourceId`]; reconstruct with `db.source_file(SourceId::new(file))`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompletionData {
    /// The defining file's source id (raw index).
    pub file: u32,
    /// The definition's fully-qualified name.
    pub name: String,
}

/// One completion candidate.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CompletionItem {
    /// The text to insert.
    pub label: String,
    /// The candidate's kind.
    pub kind: CompletionKind,
    /// A rendered type (or other detail), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The definition's identity, when it has one (value/function/constructor
    /// items); `None` for record fields and locals, which have no addressable
    /// definition. Lets `completionItem/resolve` fetch docs lazily.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<CompletionData>,
}

/// `textDocument/completion` result.
#[derive(Debug, Serialize)]
pub struct CompletionResult {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    /// The candidates, deduplicated and sorted by label.
    pub items: Vec<CompletionItem>,
}

// Matching labels are ordered by kind before deduplication.
impl PartialOrd for CompletionKind {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for CompletionKind {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (*self as u8).cmp(&(*other as u8))
    }
}

/// An inferred-type hint to render at a byte `offset` (just after a binder),
/// e.g. `: Int`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InlayHint {
    /// Byte offset at which to show the hint (the end of the binder).
    pub offset: u32,
    /// The hint text, including its leading `: `.
    pub label: String,
}

/// The semantic token classes, in legend order (the index of each name is the
/// `tokenType` the editor receives).
pub const SEMANTIC_TOKEN_TYPES: &[&str] = &[
    "keyword",
    "function",
    "variable",
    "type",
    "typeParameter",
    "enumMember",
    "namespace",
    "number",
    "string",
    "operator",
    "comment",
];

/// The class of a semantic token.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SemKind {
    Keyword,
    Function,
    Variable,
    Type,
    TypeParameter,
    EnumMember,
    Namespace,
    Number,
    String,
    Operator,
    Comment,
}

impl SemKind {
    fn name(self) -> &'static str {
        match self {
            SemKind::Keyword => "keyword",
            SemKind::Function => "function",
            SemKind::Variable => "variable",
            SemKind::Type => "type",
            SemKind::TypeParameter => "typeParameter",
            SemKind::EnumMember => "enumMember",
            SemKind::Namespace => "namespace",
            SemKind::Number => "number",
            SemKind::String => "string",
            SemKind::Operator => "operator",
            SemKind::Comment => "comment",
        }
    }

    /// The token's index in [`SEMANTIC_TOKEN_TYPES`] (its LSP `tokenType`).
    #[must_use]
    pub fn index(self) -> u32 {
        SEMANTIC_TOKEN_TYPES.iter().position(|&t| t == self.name()).unwrap_or(0) as u32
    }
}

/// A classified source token: a byte range and its class.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct SemToken {
    /// Start byte offset.
    pub offset: u32,
    /// Length in bytes.
    pub length: u32,
    /// The token's class.
    pub kind: SemKind,
}

/// A single text replacement within a file.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CodeActionEdit {
    /// The span to replace.
    pub span: SpanJson,
    /// The replacement text.
    pub new_text: String,
}

/// One offered code action: a titled set of edits.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CodeAction {
    /// The human-readable action title.
    pub title: String,
    /// The action kind (always `"quickfix"` for now).
    pub kind: String,
    /// The edits the action applies.
    pub edits: Vec<CodeActionEdit>,
}
