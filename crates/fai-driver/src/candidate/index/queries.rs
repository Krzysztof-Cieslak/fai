//! Present semantic facts from the compiled Fai documents in the CLI schemas.

use std::collections::{BTreeMap, BTreeSet};

use fai_db::SourceFile;
use fai_ide::query::ApiExport;
use fai_ide::repr::{CapOrigin, Capability, Location, SymbolKind, SymbolRef, TypeRepr, Visibility};
use fai_ide::{
    ApiModuleExport, ApiResult, CallEdge, CallHierarchyResult, CapsResult, DefResult,
    DependentsResult, DocsResult, OutlineNode, OutlineResult, RefsResult, SearchHit, SearchResult,
    SymbolsResult, TypeResult,
};
use fai_span::SourceId;

use super::{Analysis, Position, Request, Use, VERSION, display, request};
use crate::{QueryRequest, QueryResult};

fn limit<T>(rows: &mut Vec<T>, count: Option<usize>) -> bool {
    let Some(limit) = count else { return false };
    let truncated = rows.len() > limit;
    rows.truncate(limit);
    truncated
}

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
        let truncated = limit(&mut symbols, count);
        SymbolsResult { schema_version: VERSION, symbols, truncated }
    }

    fn outline_at(&self, id: SourceId, scope: &str) -> Vec<OutlineNode> {
        let file = self.file(id);
        let mut nodes: Vec<_> = file
            .definitions
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| {
                // Foreign declarations have a symbol and signature, but no
                // binding body in the document outline.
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

    fn api(&self, module: &str) -> ApiResult {
        let mut exports = Vec::new();
        let mut modules = Vec::new();
        if let Some(id) = self.selected_module(module) {
            for (i, _) in self.file(id).definitions.iter().enumerate() {
                let Some(symbol) = self.symbol((id, i)) else { continue };
                if symbol.visibility != Visibility::Private {
                    let (doc, contracts) = self.docs((id, i));
                    exports.push(ApiExport { symbol, doc, contracts });
                }
            }
            for (alias, target) in &self.file(id).exports {
                if let Some((&id, file)) = self
                    .index
                    .files
                    .iter()
                    .find(|(_, doc)| target.split('.').next() == Some(&doc.root))
                    && let Some(span) = self.span(id, file.header)
                {
                    modules.push(ApiModuleExport {
                        name: alias.clone(),
                        target: display(target),
                        span,
                    });
                }
            }
        }
        exports.sort_by(|a, b| a.symbol.path.cmp(&b.symbol.path));
        ApiResult { schema_version: VERSION, exports, modules, module: module.to_owned() }
    }

    fn edges(&self, target: Position, inbound: bool) -> Vec<CallEdge> {
        let mut grouped = BTreeMap::new();
        for (pos, item) in self.entries() {
            if (inbound && !self.index.selected.contains(&pos.0)) || (!inbound && pos != target) {
                continue;
            }
            for Use(range, _, key, _) in &item.references {
                let Some(&callee) = self.index.definitions.get(key) else { continue };
                if inbound && callee != target {
                    continue;
                }
                if let Some(site) = self.location(pos.0, *range) {
                    grouped
                        .entry(if inbound { pos } else { callee })
                        .or_insert_with(Vec::new)
                        .push(site);
                }
            }
        }
        let mut edges: Vec<_> = grouped
            .into_iter()
            .filter_map(|(position, mut sites)| {
                sites.sort_by_key(|s| s.span.byte_start);
                Some(CallEdge { symbol: self.symbol(position)?, sites })
            })
            .collect();
        edges.sort_by(|a, b| a.symbol.path.cmp(&b.symbol.path));
        edges
    }

    fn dependents(&self, target: Position, transitive: bool) -> Vec<SymbolRef> {
        let mut reverse = BTreeMap::new();
        for (pos, entry) in self.entries().filter(|(pos, _)| self.index.selected.contains(&pos.0)) {
            for Use(_, _, key, _) in &entry.references {
                reverse.entry(key).or_insert_with(BTreeSet::new).insert(pos);
            }
        }
        let mut found = BTreeSet::from([target]);
        let mut stack = vec![target];
        while let Some(next) = stack.pop() {
            for &pos in reverse.get(&self.entry(next).key).into_iter().flatten() {
                if found.insert(pos) && transitive {
                    stack.push(pos)
                }
            }
        }
        found.remove(&target);
        let mut entries = found.into_iter().filter_map(|p| self.symbol(p)).collect::<Vec<_>>();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        entries
    }

    fn caps(&self, target: Position) -> Vec<Capability> {
        let mut found = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let mut pending = vec![target];
        while let Some(pos) = pending.pop() {
            if !seen.insert(pos) {
                continue;
            }
            let entry = self.entry(pos);
            for (name, ty) in &entry.capabilities {
                let item = found.entry((ty, name)).or_insert_with(|| Capability {
                    name: name.clone(),
                    ty: ty.clone(),
                    via: vec![],
                    origin: if pos == target {
                        CapOrigin::Parameter
                    } else {
                        CapOrigin::Transitive
                    },
                });
                let via = entry.name_in(&self.file(pos.0).root).to_owned();
                if item.origin == CapOrigin::Transitive && !item.via.contains(&via) {
                    item.via.push(via);
                }
            }
            pending.extend(
                entry.dependencies.iter().filter_map(|key| self.index.definitions.get(key)),
            );
        }
        found.into_values().collect()
    }

    fn search(&self, pattern: &str, count: Option<usize>) -> Result<SearchResult, String> {
        let files = self.session.user_files();
        let mut job = Request::new("search", &files);
        let args = [pattern.to_owned()];
        job.args = &args;
        let mut reply = request(self.session, job)?;
        let matches: Vec<(String, u8)> = serde_json::from_value(reply.data["matches"].take())
            .map_err(|error| format!("invalid search reply: {error}"))?;
        let mut results = Vec::with_capacity(matches.len());
        for (name, rank) in matches {
            let &pos = self.index.definitions.get(&name).ok_or("unknown type search result")?;
            let symbol = self.symbol(pos).ok_or("missing type search location")?;
            let ty = TypeRepr { display: self.entry(pos).ty() };
            results.push(SearchHit { symbol, ty, score: f64::from(rank) / 10.0 });
        }
        results.sort_by(|left, right| {
            right
                .score
                .total_cmp(&left.score)
                .then_with(|| left.symbol.path.cmp(&right.symbol.path))
        });
        let truncated = limit(&mut results, count);
        Ok(SearchResult { schema_version: VERSION, query: pattern.to_owned(), results, truncated })
    }

    pub(super) fn query(&self, request: &QueryRequest) -> QueryResult {
        let schema_version = VERSION;
        let name = match request {
            QueryRequest::Symbols { module, limit } => {
                return QueryResult::from_serializable(
                    &self.symbols(module.as_deref(), "", *limit),
                    true,
                );
            }
            QueryRequest::Api { module } => {
                return QueryResult::from_serializable(&self.api(module), true);
            }
            QueryRequest::Search { pattern, limit } => {
                return match self.search(pattern, *limit) {
                    Ok(result) => QueryResult::from_serializable(&result, true),
                    Err(error) => QueryResult::from_serializable(
                        &serde_json::json!({"schemaVersion": VERSION, "error": error}),
                        false,
                    ),
                };
            }
            QueryRequest::Outline { target } => {
                let outline = self
                    .selected_module(target)
                    .or_else(|| self.by_path(target).filter(|id| self.index.selected.contains(id)))
                    .map_or_else(Vec::new, |file| self.outline_at(file, &self.file(file).root));
                return QueryResult::from_serializable(
                    &OutlineResult { schema_version, outline },
                    true,
                );
            }
            QueryRequest::Unsupported { name } => {
                return QueryResult::from_serializable(
                    &serde_json::json!({"schemaVersion": VERSION, "error": format!("`fai query {name}` is not implemented yet")}),
                    false,
                );
            }
            QueryRequest::Def { target }
            | QueryRequest::Type { target }
            | QueryRequest::Docs { target }
            | QueryRequest::Refs { target, .. }
            | QueryRequest::Callers { target }
            | QueryRequest::Callees { target }
            | QueryRequest::Dependents { target, .. }
            | QueryRequest::Caps { target } => target,
        };
        let pos = self.resolve(name);
        let target = pos.and_then(|pos| self.symbol(pos));
        let ok = target.is_some();
        match request {
            QueryRequest::Def { .. } => {
                let definitions = target
                    .iter()
                    .map(|s| Location { span: s.span.clone(), preview: None })
                    .collect();
                QueryResult::from_serializable(
                    &DefResult { schema_version, target, definitions },
                    ok,
                )
            }
            QueryRequest::Type { .. } => {
                let ty = TypeRepr {
                    display: pos.map_or_else(|| "{unknown}".into(), |p| self.entry(p).ty()),
                };
                QueryResult::from_serializable(&TypeResult { schema_version, target, ty }, ok)
            }
            QueryRequest::Docs { .. } => {
                let (doc, contracts) = pos.map(|p| self.docs(p)).unwrap_or_default();
                QueryResult::from_serializable(
                    &DocsResult { schema_version, target, doc, contracts },
                    ok,
                )
            }
            QueryRequest::Refs { limit: count, .. } => {
                let mut references =
                    pos.map(|p| self.uses(&self.entry(p).key, false, false)).unwrap_or_default();
                let truncated = limit(&mut references, *count);
                QueryResult::from_serializable(
                    &RefsResult { schema_version, target, references, truncated },
                    ok,
                )
            }
            QueryRequest::Callers { .. } | QueryRequest::Callees { .. } => {
                let edges = pos
                    .map(|p| self.edges(p, matches!(request, QueryRequest::Callers { .. })))
                    .unwrap_or_default();
                QueryResult::from_serializable(
                    &CallHierarchyResult { schema_version, target, edges },
                    ok,
                )
            }
            QueryRequest::Caps { .. } => {
                let capabilities = pos.map(|p| self.caps(p)).unwrap_or_default();
                QueryResult::from_serializable(
                    &CapsResult { schema_version, target, capabilities },
                    ok,
                )
            }
            QueryRequest::Dependents { transitive, limit: count, .. } => {
                let mut dependents =
                    pos.map(|p| self.dependents(p, *transitive)).unwrap_or_default();
                let truncated = limit(&mut dependents, *count);
                QueryResult::from_serializable(
                    &DependentsResult {
                        schema_version,
                        target,
                        dependents,
                        transitive: *transitive,
                        truncated,
                    },
                    ok,
                )
            }
            _ => unreachable!("non-symbol queries returned before target lookup"),
        }
    }
}
