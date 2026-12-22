//! Project resolved names, inferred types, and token ranges into editor answers.

mod completion;
mod rename;

use std::collections::BTreeMap;

use fai_db::SourceFile;
use fai_ide::repr::{Location, TypeRepr};
use fai_ide::{DefResult, HoverResult, InlayHint, ParamInfo, SemKind, SemToken, SignatureHelp};
use fai_span::SourceId;

use super::{Analysis, Call, Expression, Import, Local, Range, Use, VERSION, display};

struct Occurrence<'a> {
    range: Range,
    key: &'a str,
    name: &'a str,
    ty: Option<&'a str>,
}

// A qualified expression's member is classified by its resolution. Only a
// bare module immediately followed by that member gets a namespace token.
fn direct_qualifier(tokens: &[(Range, String)], full: Range, member: Range) -> bool {
    if full.0 == member.0 {
        return false;
    }
    let start = tokens.partition_point(|token| token.0.0 < full.0);
    tokens[start..]
        .iter()
        .take_while(|token| token.0.0 < member.0)
        .map(|token| token.1.as_str())
        .filter(|kind| *kind != "Comment")
        .eq(["UpperIdent", "Dot"])
}

impl Analysis<'_> {
    /// Front-end diagnostics on the exact snapshot used for the editor answers.
    #[must_use]
    pub fn diagnostics(&self) -> &[fai_diagnostics::Diagnostic] {
        &self.index.diagnostics
    }

    fn occurrence(&self, id: SourceId, at: u32) -> Option<Occurrence<'_>> {
        let doc = self.index.files.get(&id)?;
        for entry in &doc.definitions {
            if !entry.span.contains(at) && !entry.signature.contains(at) {
                continue;
            }
            for Local(range, key, name, ty, ..) in &entry.locals {
                if range.contains(at) {
                    return Some(Occurrence { range: *range, key, name, ty: ty.as_deref() });
                }
            }
            for Use(full, range, key, name) in &entry.references {
                if full.contains(at) {
                    let ty = entry
                        .expressions
                        .iter()
                        .find(|expr| expr.0 == *full)
                        .map(|expr| expr.1.as_str());
                    return Some(Occurrence { range: *range, key, name, ty });
                }
            }
            if entry.contract().is_none() {
                for range in [entry.name, entry.annotation] {
                    if range.contains(at) {
                        return Some(Occurrence {
                            range,
                            key: &entry.key,
                            name: entry.key.rsplit('.').next()?,
                            ty: entry.ty.as_deref(),
                        });
                    }
                }
            }
        }
        for variant in &doc.constructors {
            if variant.2.contains(at) {
                return Some(Occurrence {
                    range: variant.2,
                    key: &variant.0,
                    name: variant.0.rsplit('.').next()?,
                    ty: variant.4.as_deref(),
                });
            }
        }
        None
    }

    /// Type of the innermost expression, binder or declaration under the cursor.
    #[must_use]
    pub fn hover(&self, file: SourceFile, at: u32) -> Option<HoverResult> {
        let id = self.source(file);
        let doc = self.index.files.get(&id)?;
        let subject = self.occurrence(id, at);
        let expression = doc
            .definitions
            .iter()
            .flat_map(|def| &def.expressions)
            .filter(|expr| expr.0.contains(at))
            .min_by_key(|expr| expr.0.len());
        let pos = subject.as_ref().and_then(|hit| self.index.definitions.get(hit.key)).copied();
        let (doc, contracts) = pos.map(|p| self.docs(p)).unwrap_or_default();
        let (name, range, ty) = if let Some(hit) = subject {
            let range = expression
                .filter(|e| {
                    e.0.1 == hit.range.1
                        && e.0.0 <= hit.range.0
                        && e.1.as_str() == hit.ty.unwrap_or("")
                })
                .map_or(hit.range, |e| e.0);
            let ty = hit.ty.or_else(|| pos.and_then(|p| self.entry(p).ty.as_deref()))?;
            let name = pos.map_or(hit.name, |p| self.entry(p).name_in(&self.file(p.0).root));
            (Some(name.to_owned()), range, ty)
        } else {
            let Expression(range, ty, _) = expression?;
            (None, *range, ty.as_str())
        };
        Some(HoverResult {
            schema_version: VERSION,
            name,
            doc,
            contracts,
            span: self.span(id, range),
            ty: Some(TypeRepr { display: display(ty) }),
        })
    }

    /// Find a declaration by resolved identity, including imported modules.
    #[must_use]
    pub fn definition(&self, file: SourceFile, at: u32) -> Option<DefResult> {
        let id = self.source(file);
        let doc = self.index.files.get(&id)?;
        let mut target = None;
        let location = if let Some(Import(_, _, destination, _)) =
            doc.imports.iter().find(|import| import.0.contains(at))
        {
            let root = destination.split('.').next()?;
            let (&source, other) = self.index.files.iter().find(|(_, f)| f.root == root)?;
            self.location(source, other.header)?
        } else {
            let hit = self.occurrence(id, at)?;
            if let Some(&pos) = self.index.definitions.get(hit.key) {
                target = self.symbol(pos);
                self.location(pos.0, self.entry(pos).span)?
            } else if let Some(&(source, index)) = self.index.constructors.get(hit.key) {
                self.location(source, self.file(source).constructors[index].1)?
            } else {
                let range = doc
                    .definitions
                    .iter()
                    .flat_map(|def| &def.locals)
                    .filter(|local| local.1 == hit.key)
                    .map(|local| local.0)
                    .min()?;
                self.location(id, range)?
            }
        };
        Some(DefResult { schema_version: VERSION, target, definitions: vec![location] })
    }

    pub(super) fn uses(&self, key: &str, include_declaration: bool, editor: bool) -> Vec<Location> {
        let mut sites = Vec::new();
        for (&id, doc) in &self.index.files {
            if !editor && !self.index.selected.contains(&id) {
                continue;
            }
            for def in &doc.definitions {
                if include_declaration {
                    if def.key == key {
                        sites.extend([def.name, def.annotation].map(|range| (id, range)));
                    }
                    sites.extend(
                        def.locals.iter().filter(|local| local.1 == key).map(|l| (id, l.0)),
                    );
                }
                for Use(full, last, target, _) in &def.references {
                    if target == key {
                        sites.push((id, if editor { *last } else { *full }));
                    }
                }
            }
            if include_declaration {
                sites.extend(doc.constructors.iter().filter(|v| v.0 == key).map(|v| (id, v.2)));
            }
        }
        let mut rows = sites
            .into_iter()
            .filter_map(|(id, range)| self.location(id, range))
            .collect::<Vec<_>>();
        rows.sort_by(|a, b| {
            (&a.span.file, a.span.byte_start).cmp(&(&b.span.file, b.span.byte_start))
        });
        rows.dedup_by(|a, b| {
            a.span.source == b.span.source && a.span.byte_start == b.span.byte_start
        });
        rows
    }

    /// Name-token occurrences, optionally including the signature and binding.
    #[must_use]
    pub fn references(&self, file: SourceFile, at: u32, declarations: bool) -> Vec<Location> {
        self.occurrence(self.source(file), at)
            .map_or_else(Vec::new, |hit| self.uses(hit.key, declarations, true))
    }

    /// Inferred local types, clipped to the requested byte interval.
    #[must_use]
    pub fn inlay_hints(&self, file: SourceFile, start: u32, end: u32) -> Vec<InlayHint> {
        let Some(doc) = self.index.files.get(&self.source(file)) else { return vec![] };
        let mut rows = doc
            .definitions
            .iter()
            .flat_map(|def| &def.locals)
            .filter_map(|Local(range, _, _, ty, ..)| {
                let offset = range.1;
                let label = format!(": {}", display(ty.as_deref()?));
                (start <= offset && offset <= end).then_some(InlayHint { offset, label })
            })
            .collect::<Vec<_>>();
        rows.sort_by(|a, b| (a.offset, &a.label).cmp(&(b.offset, &b.label)));
        rows.dedup();
        rows
    }

    /// Signature of the call enclosing the cursor, including a trailing argument gap.
    #[must_use]
    pub fn signature_help(&self, file: SourceFile, offset: u32) -> Option<SignatureHelp> {
        let id = self.source(file);
        let doc = self.index.files.get(&id)?;
        let text = self.text(id)?;
        let covers = |range: Range| {
            range.0 <= offset
                && (offset <= range.1
                    || Range(range.1, offset).text(text).is_some_and(|gap| gap.trim().is_empty()))
        };
        let Call(_, head, key, name, output, params, args) = doc
            .definitions
            .iter()
            .flat_map(|def| &def.calls)
            .filter(|call| {
                covers(call.0) && !call.5.is_empty() && (!call.6.is_empty() || offset > call.0.1)
            })
            .max_by_key(|call| call.0.len())?;
        let callee = self
            .index
            .definitions
            .get(key)
            .map(|&p| self.entry(p).name_in(&self.file(p.0).root))
            .or_else(|| (!name.is_empty()).then_some(name))
            .or_else(|| head.text(text).filter(|name| name.chars().all(char::is_alphanumeric)));
        let mut label = callee.map_or_else(String::new, |name| format!("{name} : "));
        let mut parameters = Vec::new();
        for param in params {
            let piece = display(param);
            let start = label.encode_utf16().count() as u32;
            label.push_str(&piece);
            let end = label.encode_utf16().count() as u32;
            parameters.push(ParamInfo { start, end });
            label.push_str(" -> ");
        }
        label.push_str(&display(output));
        let before = args.iter().filter(|arg| arg.1 < offset).count();
        Some(SignatureHelp {
            schema_version: VERSION,
            label,
            parameters,
            active_parameter: before.min(params.len() - 1) as u32,
        })
    }

    /// Lexical tokens with constructor, namespace and function classifications.
    #[must_use]
    pub fn tokens(&self, file: SourceFile) -> Vec<SemToken> {
        let id = self.source(file);
        let Some(doc) = self.index.files.get(&id) else { return vec![] };
        let mut classes = BTreeMap::new();
        for import in &doc.imports {
            for part in &import.3 {
                classes.insert(part.0, SemKind::Namespace);
            }
        }
        for def in &doc.definitions {
            for Use(full, last, key, _) in &def.references {
                let kind = if self.index.constructors.contains_key(key) {
                    SemKind::EnumMember
                } else if let Some(&pos) = self.index.definitions.get(key) {
                    if self.entry(pos).function { SemKind::Function } else { SemKind::Variable }
                } else {
                    continue;
                };
                if direct_qualifier(&doc.tokens, *full, *last) {
                    classes.insert(full.0, SemKind::Namespace);
                }
                classes.insert(last.0, kind);
            }
        }
        doc.tokens
            .iter()
            .filter_map(|(range, token)| {
                let kind = match token.as_str() {
                    "Module" | "Import" | "Let" | "Type" | "Interface" | "Match" | "With"
                    | "If" | "Then" | "Else" | "Fun" | "Public" | "Example" | "Forall" | "As" => {
                        SemKind::Keyword
                    }
                    "Int" | "Float" => SemKind::Number,
                    "String" | "Char" => SemKind::String,
                    "Operator" | "Arrow" | "Equals" | "Pipe" | "ColonColon" => SemKind::Operator,
                    "TypeVar" => SemKind::TypeParameter,
                    "Comment" => SemKind::Comment,
                    "LowerIdent" => *classes.get(&range.0).unwrap_or(&SemKind::Variable),
                    "UpperIdent" => *classes.get(&range.0).unwrap_or(&SemKind::Type),
                    _ => return None,
                };
                Some(SemToken { offset: range.0, length: range.len(), kind })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_module_qualifier_ignores_intervening_comments() {
        let tokens = [
            (Range(1, 2), "UpperIdent".to_owned()),
            (Range(3, 8), "Comment".to_owned()),
            (Range(8, 9), "Dot".to_owned()),
            (Range(9, 12), "LowerIdent".to_owned()),
        ];
        assert!(direct_qualifier(&tokens, Range(1, 12), Range(9, 12)));
    }

    #[test]
    fn a_nested_path_has_no_bare_module_receiver() {
        let tokens = [
            (Range(0, 1), "UpperIdent".to_owned()),
            (Range(1, 2), "Dot".to_owned()),
            (Range(2, 3), "UpperIdent".to_owned()),
            (Range(3, 4), "Dot".to_owned()),
            (Range(4, 5), "LowerIdent".to_owned()),
        ];
        assert!(!direct_qualifier(&tokens, Range(0, 5), Range(4, 5)));
    }
}
