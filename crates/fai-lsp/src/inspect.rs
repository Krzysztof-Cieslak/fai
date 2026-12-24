//! Native workspace reads. Fai supplies byte offsets and
//! receives the compiler's values with a source table for cross-file spans.

use std::collections::BTreeMap;

use fai_db::SourceFile;
use fai_driver::candidate;
use fai_ide::repr::{SpanJson, SymbolRef};
use lsp_types::Url;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::host::Host;

#[derive(Deserialize)]
#[serde(tag = "kind")]
pub(super) enum Query {
    Hover { offset: u32 },
    Definition { offset: u32 },
    References { offset: u32, declaration: bool },
    Prepare { offset: u32 },
    Rename { offset: u32, name: String },
    Complete { offset: u32 },
    Signature { offset: u32 },
    Actions { start: u32, end: u32 },
    Hints { start: u32, end: u32 },
    Format { hunks: bool },
    Tokens,
    Outline,
}

struct Sources<'a> {
    host: &'a Host,
    files: BTreeMap<u32, Value>,
}

impl Sources<'_> {
    fn span(&mut self, span: &SpanJson) -> Value {
        let id = span.source.raw();
        if let std::collections::btree_map::Entry::Vacant(entry) = self.files.entry(id) {
            let db = self.host.session.db();
            if let Some(file) = db.source_file(span.source) {
                let uri = if file.is_std(db) {
                    self.host.standard.uri(file.path(db)).cloned()
                } else {
                    Url::from_file_path(self.host.root.join(file.path(db))).ok()
                };
                if let Some(uri) = uri {
                    entry.insert(json!({
                        "source":id, "uri":uri, "text":file.text(db),
                        "readOnly":self.host.session.is_read_only(file),
                    }));
                }
            }
        }
        json!({"source":id, "byteStart":span.byte_start, "byteEnd":span.byte_end})
    }

    fn symbol(&mut self, value: &SymbolRef) -> Value {
        json!({"span": self.span(&value.span), "name":value.name, "kind":value.kind,
            "module":value.module,"signature":value.signature})
    }

    fn outline(&mut self, node: &fai_ide::OutlineNode) -> Value {
        let mut result = self.symbol(&node.symbol);
        result["children"] = Value::Array(node.children.iter().map(|n| self.outline(n)).collect());
        result
    }

    fn finish(self, value: Value) -> Value {
        let files = Value::Array(self.files.into_values().collect());
        let mut fields = serde_json::Map::new();
        fields.insert("files".into(), files);
        fields.insert("value".into(), value);
        Value::Object(fields)
    }
}

impl Host {
    pub(super) fn symbols(&self, search: &str) -> Value {
        let Ok(index) = candidate::analysis(&self.session) else { return Value::Null };
        let mut sources = Sources { host: self, files: BTreeMap::new() };
        let symbols = index.symbols(None, search, None).symbols;
        let entries = symbols.iter().map(|symbol| sources.symbol(symbol)).collect();
        sources.finish(Value::Array(entries))
    }

    pub(super) fn inspect(&self, file: SourceFile, query: Query) -> Result<Value, String> {
        let mut sources = Sources { host: self, files: BTreeMap::new() };
        if let Query::Format { hunks } = query {
            if self.session.is_read_only(file) {
                return Ok(Value::Null);
            }
            let formatted = self.session.format(&[file]);
            let Some(output) = formatted.files.first() else { return Ok(Value::Null) };
            let value = if hunks {
                line_changes(file.text(self.session.db()), &output.formatted)
            } else {
                json!(output.formatted)
            };
            return Ok(sources.finish(value));
        }
        let index = if matches!(query, Query::Outline) {
            candidate::analysis(&self.session)?
        } else {
            candidate::document(&self.session, file)?
        };
        let value = match query {
            Query::Hover { offset } => json!(index.hover(file, offset)),
            Query::Signature { offset } => json!(index.signature_help(file, offset)),
            Query::Complete { offset } => json!(index.completions(file, offset)),
            Query::Hints { start, end } => json!(index.inlay_hints(file, start, end)),
            Query::Definition { offset } => {
                let Some(target) = index.definition(file, offset) else { return Ok(Value::Null) };
                Value::Array(target.definitions.iter().map(|row| sources.span(&row.span)).collect())
            }
            Query::References { offset, declaration } => {
                let locations = index.references(file, offset, declaration);
                Value::Array(locations.iter().map(|row| sources.span(&row.span)).collect())
            }
            Query::Prepare { offset } => {
                let Some(target) = index.prepare_rename(file, offset) else { return Ok(Value::Null) };
                json!({"name":target.name,"span":sources.span(&target.span)})
            }
            Query::Rename { offset, name } => {
                let locations = index.rename(file, offset, &name).map_err(|e| e.to_string())?;
                Value::Array(locations.iter().map(|row| sources.span(&row.span)).collect())
            }
            Query::Actions { start, end } => {
                let rows = index.code_actions(file, start, end);
                Value::Array(rows.into_iter().map(|action| {
                    let edits = action.edits.into_iter().map(|edit| {
                        json!({"span":sources.span(&edit.span), "text":edit.new_text})
                    }).collect::<Vec<_>>();
                    json!({"title":action.title, "edits":edits})
                }).collect())
            }
            Query::Outline => {
                let rows = index.outline(file).outline;
                Value::Array(rows.iter().map(|row| sources.outline(row)).collect())
            }
            Query::Tokens => Value::Array(index.tokens(file).iter().map(|token| {
                json!({"offset":token.offset, "length":token.length, "kind":token.kind.index()})
            }).collect()),
            Query::Format { .. } => unreachable!("format does not query the index"),
        };
        Ok(sources.finish(value))
    }
}

fn line_changes(original: &str, formatted: &str) -> Value {
    use similar::{DiffTag, TextDiff};

    let diff = TextDiff::from_lines(original, formatted);
    let lines = diff.new_slices();
    let changes = diff.ops().iter().filter_map(|op| {
        let (tag, old, new) = op.as_tag_tuple();
        (tag != DiffTag::Equal).then(|| {
            json!({
                "start":old.start, "end":old.end,"text":lines[new].concat(),
            })
        })
    });
    Value::Array(changes.collect())
}
