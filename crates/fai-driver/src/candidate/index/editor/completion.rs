//! Scope-sensitive completions and diagnostic edits over a Fai document index.

use std::collections::BTreeMap;

use fai_db::SourceFile;
use fai_ide::{
    CodeAction, CodeActionEdit, CompletionData, CompletionDocs, CompletionItem,
    CompletionKind as Kind, CompletionResult,
};
use fai_span::SourceId;

use super::super::{Analysis, Constructor, Document, Local, Range, VERSION, display};

fn item(label: &str, kind: Kind, detail: Option<String>) -> CompletionItem {
    CompletionItem { label: label.to_owned(), kind, detail, data: None }
}

fn member_context(source: &str, at: u32) -> Option<(&str, u32)> {
    let before = source.get(..at as usize)?;
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let base = before.trim_end_matches(is_name).strip_suffix('.')?;
    let name = base.rsplit(|c| !is_name(c) && c != '.').next()?;
    (!name.is_empty()).then_some((name, base.len() as u32))
}

impl Analysis<'_> {
    fn visible(&self, requester: SourceId, provider: SourceId, access: &str) -> bool {
        let db = self.session.db();
        requester == provider
            || access == "public"
            || (access == "internal"
                && db
                    .source_file(requester)
                    .zip(db.source_file(provider))
                    .is_some_and(|(a, b)| a.origin(db) == b.origin(db)))
    }

    fn members(&self, id: SourceId, scope: &str, modules: bool, out: &mut Vec<CompletionItem>) {
        let root = scope.split('.').next().unwrap_or(scope);
        let Some((&source, doc)) = self.index.files.iter().find(|(_, f)| f.root == root) else {
            return;
        };
        let mut offer = |key: &str, access: &str, kind, ty| {
            let Some((prefix, label)) = key.rsplit_once('.') else { return };
            if scope != prefix || !self.visible(id, source, access) {
                return;
            }
            let mut value = item(label, kind, ty);
            value.data = Some(CompletionData {
                file: source.raw(),
                name: key
                    .strip_prefix(root)
                    .and_then(|k| k.strip_prefix('.'))
                    .unwrap_or(key)
                    .to_owned(),
            });
            out.push(value);
        };
        for def in doc.definitions.iter().filter(|d| d.contract().is_none()) {
            let kind = if def.function { Kind::Function } else { Kind::Value };
            offer(&def.key, &def.visibility, kind, Some(def.ty()));
        }
        for Constructor(key, _, _, access, ty) in &doc.constructors {
            offer(key, access, Kind::Constructor, ty.as_deref().map(display));
        }
        if modules {
            for (nested, _) in &doc.nested {
                if let Some((parent, label)) = nested.rsplit_once('.')
                    && parent == scope
                {
                    out.push(item(label, Kind::Module, None));
                }
            }
            if scope == root {
                for alias in doc.exports.keys() {
                    out.push(item(alias, Kind::Module, None));
                }
            }
        }
    }

    fn resolve_module(&self, doc: &Document, name: &str, offset: u32) -> Option<String> {
        let mut names = name.split('.');
        let first = names.next()?;
        let mut scope = doc
            .nested
            .iter()
            .filter(|(key, _)| {
                key.rsplit_once('.').is_some_and(|(parent, child)| {
                    child == first
                        && (parent == doc.root
                            || doc
                                .nested
                                .iter()
                                .any(|(q, span)| q == parent && span.contains(offset)))
                })
            })
            .max_by_key(|(key, _)| key.len())
            .map(|(key, _)| key.clone())
            .or_else(|| doc.modules.get(first).cloned())
            .or_else(|| {
                self.index
                    .files
                    .iter()
                    .any(|(&id, f)| {
                        f.root == first
                            && self
                                .session
                                .db()
                                .source_file(id)
                                .is_some_and(|file| file.is_std(self.session.db()))
                    })
                    .then(|| first.to_owned())
            })?;
        for next in names {
            scope = self
                .index
                .files
                .values()
                .find(|file| file.root == scope)
                .and_then(|file| file.exports.get(next))
                .cloned()
                .unwrap_or_else(|| format!("{scope}.{next}"));
        }
        Some(scope)
    }

    /// Offer visible locals, module members or inferred record fields.
    #[must_use]
    pub fn completions(&self, file: SourceFile, at: u32) -> Option<CompletionResult> {
        let id = self.source(file);
        let doc = self.index.files.get(&id)?;
        let mut items = vec![];
        match member_context(self.text(id)?, at) {
            Some((name, dot))
                if name
                    .split('.')
                    .all(|s| s.as_bytes().first().is_some_and(u8::is_ascii_uppercase)) =>
            {
                if let Some(scope) = self.resolve_module(doc, name, dot) {
                    self.members(id, &scope, true, &mut items);
                }
            }
            Some((_, dot)) => {
                if let Some(expr) = doc
                    .definitions
                    .iter()
                    .flat_map(|d| &d.expressions)
                    .filter(|e| e.0.1 == dot)
                    .max_by_key(|e| e.0.len())
                {
                    items.extend(
                        expr.2.iter().map(|(name, ty)| item(name, Kind::Field, Some(display(ty)))),
                    );
                }
            }
            None => {
                let mut locals: Vec<_> = doc
                    .definitions
                    .iter()
                    .flat_map(|d| &d.locals)
                    .filter(|l| l.4.contains(at))
                    .collect();
                locals.sort_by_key(|l| l.4.len());
                for Local(_, _, name, ty, ..) in locals {
                    items.push(item(name, Kind::Value, ty.as_deref().map(display)));
                }
                for (scope, range) in &doc.nested {
                    if range.contains(at) {
                        self.members(id, scope, false, &mut items);
                    }
                }
                self.members(id, &doc.root, false, &mut items);
                self.members(id, "Prelude", false, &mut items);
                for import in &doc.imports {
                    if !import.2.is_empty() {
                        items.push(item(&import.1, Kind::Module, None));
                    }
                }
            }
        }
        items.sort_by(|a, b| a.label.cmp(&b.label).then(a.kind.cmp(&b.kind)));
        items.dedup_by(|a, b| a.label == b.label && a.kind == b.kind);
        Some(CompletionResult { schema_version: VERSION, items })
    }

    /// Resolve the declaration selected by a previous completion request.
    #[must_use]
    pub fn completion_docs(&self, data: &CompletionData) -> Option<CompletionDocs> {
        let id = SourceId::new(data.file);
        let doc = self.index.files.get(&id)?;
        let i = doc.definitions.iter().position(|entry| entry.name_in(&doc.root) == data.name)?;
        let (doc, contracts) = self.docs((id, i));
        Some(CompletionDocs { doc, contracts })
    }

    /// Offer qualification edits using the selected package's actual module bindings.
    #[must_use]
    pub fn code_actions(&self, file: SourceFile, start: u32, end: u32) -> Vec<CodeAction> {
        let id = self.source(file);
        let Some(doc) = self.index.files.get(&id) else { return vec![] };
        let Some(text) = self.text(id) else { return vec![] };
        let mut actions = vec![];
        for issue in self.diagnostics().iter().filter(|d| d.primary.source() == id) {
            let range = issue.primary.range();
            let range = Range(range.start().raw(), range.end().raw());
            if range.0 > end || range.1 < start {
                continue;
            }
            let Some(span) = self.span(id, range) else { continue };
            if issue.code.as_str() == "FAI3003" {
                for edit in &issue.suggestions {
                    let site = Range(edit.span.start().raw(), edit.span.end().raw());
                    if let Some(span) = self.span(id, site) {
                        actions.push(CodeAction {
                            title: "Add the inferred signature".into(),
                            kind: "quickfix".into(),
                            edits: vec![CodeActionEdit {
                                span,
                                new_text: edit.replacement.clone(),
                            }],
                        });
                    }
                }
                continue;
            }
            if !matches!(issue.code.as_str(), "FAI2001" | "FAI2002") {
                continue;
            }
            let Some(name) = range.text(text) else { continue };
            let mut modules = BTreeMap::new();
            for (&other, candidate) in &self.index.files {
                if self
                    .session
                    .db()
                    .source_file(other)
                    .is_some_and(|file| file.is_std(self.session.db()))
                {
                    modules.insert(&candidate.root, &candidate.root);
                }
            }
            modules.extend(&doc.modules);
            for (label, scope) in modules {
                if scope == &doc.root {
                    continue;
                }
                let member = format!("{scope}.{name}");
                let visible = self
                    .index
                    .definitions
                    .get(&member)
                    .is_some_and(|&pos| self.visible(id, pos.0, &self.entry(pos).visibility))
                    || self.index.constructors.get(&member).is_some_and(|&(other, i)| {
                        self.visible(id, other, &self.file(other).constructors[i].3)
                    });
                if visible {
                    let new_text = format!("{label}.{name}");
                    actions.push(CodeAction {
                        title: format!("Qualify as `{new_text}`"),
                        kind: "quickfix".into(),
                        edits: vec![CodeActionEdit { span: span.clone(), new_text }],
                    });
                }
            }
        }
        actions
    }
}
