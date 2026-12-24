//! Outline and symbol reads for the editor's document transport.

use fai_db::SourceFile;
use fai_ide::repr::{SymbolKind, SymbolRef, Visibility};
use fai_ide::{OutlineNode, OutlineResult, SymbolsResult};
use fai_span::SourceId;

use super::{Analysis, VERSION, display};

impl Analysis<'_> {
    /// User declarations in stable display-path order.
    #[must_use]
    pub fn symbols(
        &self,
        module: Option<&str>,
        query: &str,
        count: Option<usize>,
    ) -> SymbolsResult {
        let needle = query.to_lowercase();
        let mut symbols: Vec<_> = self
            .entries()
            .filter(|(pos, _)| self.index.selected.contains(&pos.0))
            .filter_map(|(pos, _)| self.symbol(pos))
            .filter(|symbol| {
                module.is_none_or(|name| name == symbol.module)
                    && symbol.name.to_lowercase().contains(&needle)
            })
            .collect();
        symbols.sort_by(|a, b| a.path.cmp(&b.path));
        let truncated = count.is_some_and(|n| symbols.len() > n);
        if let Some(count) = count {
            symbols.truncate(count);
        }
        SymbolsResult { schema_version: VERSION, symbols, truncated }
    }

    fn outline_at(&self, id: SourceId, scope: &str) -> Vec<OutlineNode> {
        let file = self.file(id);
        let mut nodes: Vec<_> = file
            .definitions
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| {
                if entry.foreign || entry.key.rsplit_once('.')?.0 != scope {
                    return None;
                }
                Some(OutlineNode { symbol: self.symbol((id, i))?, children: vec![] })
            })
            .collect();
        for (child, range) in &file.nested {
            if let Some((parent, name)) = child.rsplit_once('.')
                && parent == scope
                && let Some(span) = self.span(id, *range)
            {
                let symbol = SymbolRef {
                    name: name.into(),
                    module: display(&file.root),
                    path: display(child),
                    kind: SymbolKind::Module,
                    visibility: Visibility::Private,
                    signature: None,
                    span,
                };
                nodes.push(OutlineNode { symbol, children: self.outline_at(id, child) });
            }
        }
        nodes.sort_by(|a, b| a.symbol.name.cmp(&b.symbol.name));
        nodes
    }

    /// Lexically nested outline for an editor document.
    #[must_use]
    pub fn outline(&self, file: SourceFile) -> OutlineResult {
        let id = self.source(file);
        let outline =
            self.index.files.get(&id).map_or_else(Vec::new, |doc| self.outline_at(id, &doc.root));
        OutlineResult { schema_version: VERSION, outline }
    }
}
