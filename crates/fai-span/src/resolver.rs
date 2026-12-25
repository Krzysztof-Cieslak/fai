//! Resolving a [`Span`] to human/machine coordinates.
//!
//! [`SpanResolver`] supplies the file path, line, column and byte offsets
//! for a diagnostic. Implementations include [`crate::SourceMap`] for
//! captured sources and the workspace snapshot resolver in `fai-db`.

use camino::Utf8PathBuf;

use crate::line::LineCol;
use crate::span::Span;

/// A [`Span`] resolved to file path, line/column, and byte offsets.
///
/// The `path` is reported as the resolver knows it; relativizing to the
/// workspace root happens at the render boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSpan {
    /// Path of the file the span belongs to.
    pub path: Utf8PathBuf,
    /// 1-based start position.
    pub start: LineCol,
    /// 1-based end position.
    pub end: LineCol,
    /// Start byte offset (authoritative machine coordinate).
    pub byte_start: u32,
    /// End byte offset.
    pub byte_end: u32,
}

/// Resolves [`Span`]s into [`ResolvedSpan`]s.
///
/// Returns `None` when the span's source is unknown to the resolver, so callers
/// (renderers) can degrade gracefully rather than panic.
pub trait SpanResolver {
    /// Resolves `span` to a [`ResolvedSpan`], or `None` if its source is unknown.
    fn resolve(&self, span: Span) -> Option<ResolvedSpan>;
}
